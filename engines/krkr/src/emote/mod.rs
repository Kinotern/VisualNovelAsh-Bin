//! E-mote / M2 动作（PSB，`id: "motion"`）：部件树、关键帧、贝塞尔网格、模板遮罩。
//!
//! 一份文件有若干“角色”（`object`），每个角色有若干动作（`motion`），动作是一棵图层树；图层的内容是图（`src/…`）、
//! 空白框（`blank/宽:高:原点x:原点y`，只当变形的框）、另一个动作（`motion/角色/动作`）、形状。图层的时间是动作的时间，
//! 或者由变量决定（`parameterize`）。E-mote 的总动作在 `metadata.base`，表情、姿势都是变量。
//!
//! 求值在 [`eval`]，变量随时间的变化（时间线、眨眼、摇摆）在 [`control`]；两处都照 `emoteplayer.dll` 的静态分析。

pub mod bundle;
mod clip;
pub mod control;
pub mod eval;
pub mod part;

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex, OnceLock};

use anyhow::{Context, Result, bail, ensure};
use rayon::prelude::*;
use vnab_core::Task;
use vnab_model::raster::{self, Draw};
use vnab_model::texture::{self, Texture};

use crate::images::Image;
use crate::psb::{Psb, Value};

/// 动画最多占多少内存。
const BUDGET: f32 = 256.0 * 1024.0 * 1024.0;
/// 引擎的一秒是多少帧（`progress` 把毫秒换成 1/60 秒）。
pub const TICKS: f64 = 60.0;
/// 画布一边最大多少像素（防坏数据）。
const MAX_SIDE: f64 = 8192.0;

pub fn number(v: Option<&Value>) -> f64 {
    v.and_then(|v| v.as_f64().or_else(|| if let Value::Bool(b) = v { Some(f64::from(u8::from(*b))) } else { None })).unwrap_or(0.0)
}

pub fn integer(v: Option<&Value>) -> i64 {
    number(v) as i64
}

/// 数组（整数数组、列表都可以）。
pub fn numbers(v: Option<&Value>) -> Vec<f64> {
    match v {
        Some(Value::Array(a)) => a.iter().map(|n| *n as f64).collect(),
        Some(Value::List(l)) => l.iter().map(|x| number(Some(x))).collect(),
        _ => Vec::new(),
    }
}

/// 必须有的键。
fn need<'a>(v: &'a Value, key: &str) -> Result<&'a Value> {
    v.get(key).with_context(|| trf!("动作文件缺 {key}", "the motion file has no {key}"))
}

/// 必须有的数（整数、浮点、真假）。
fn num(v: &Value, key: &str) -> Result<f64> {
    let x = need(v, key)?;
    let n = x.as_f64().or_else(|| if let Value::Bool(b) = x { Some(f64::from(u8::from(*b))) } else { None });
    n.with_context(|| trf!("动作文件的 {key} 不是数：{}", "{key} in the motion file is not a number: {}", x.to_text()))
}

/// 必须有的字串。
fn string(v: &Value, key: &str) -> Result<String> {
    let x = need(v, key)?;
    x.as_str().map(str::to_owned).with_context(|| trf!("动作文件的 {key} 不是字串：{}", "{key} in the motion file is not a string: {}", x.to_text()))
}

/// 必须有的列表。
fn list<'a>(v: &'a Value, key: &str) -> Result<&'a [Value]> {
    let x = need(v, key)?;
    x.list().with_context(|| trf!("动作文件的 {key} 不是列表", "{key} in the motion file is not a list"))
}

/// 可以不写的数（样本里只有部分图层写了的标志位，没写的是 0）；写了却不是数的报错。
fn optional(v: &Value, key: &str) -> Result<f64> {
    if v.get(key).is_some_and(|x| !x.is_nil()) { num(v, key) } else { Ok(0.0) }
}

/// 缓动：内嵌贝塞尔控制点，或 Windows/common 共享分段三次样条。
#[derive(Debug, Clone, Default)]
pub struct Curve {
    x: Vec<f64>,
    y: Vec<f64>,
    spline: Vec<Spline>,
}

#[derive(Debug, Clone)]
struct Spline {
    x: Vec<f64>,
    y: Vec<f64>,
    p: Vec<f64>,
}

impl Curve {
    /// 写了的曲线（没写、写 null 的给 None）；点数不对的报错（3n+1 个点，x、y 一样多）。
    fn read(v: Option<&Value>) -> Result<Option<Self>> {
        let Some(v) = v.filter(|v| !v.is_nil()) else { return Ok(None) };
        let (x, y) = (numbers(v.get("x")), numbers(v.get("y")));
        let ok = x.len() >= 4 && x.len() == y.len() && (x.len() - 1) % 3 == 0;
        ensure!(ok, "{}", trf!("动作文件的缓动曲线点数不对（x {} 个、y {} 个）", "bad easing curve in the motion file ({} x, {} y)", x.len(), y.len()));
        Ok(Some(Self { x, y, spline: Vec::new() }))
    }

    /// Windows/common files may store an index into the document's easing table.
    fn read_with_table(v: Option<&Value>, easing: &[Value]) -> Result<Option<Self>> {
        let Some(Value::Int(index, _)) = v else { return Self::read(v) };
        let curve = usize::try_from(*index).ok().and_then(|i| easing.get(i)).with_context(|| trf!("缓动表没有 {index} 号曲线", "no easing curve #{index}"))?;
        if curve.dict().is_some() {
            return Self::read(Some(curve));
        }
        let sections = curve.list().context("shared easing curve is not a list")?;
        ensure!(!sections.is_empty(), "empty shared easing curve #{index}");
        let mut spline = Vec::with_capacity(sections.len());
        for section in sections {
            let (x, y, p) = (numbers(section.get("x")), numbers(section.get("y")), numbers(section.get("p")));
            ensure!(x.len() >= 2 && x.len() == y.len() && x.len() == p.len(), "invalid spline point counts");
            ensure!(x.iter().chain(&y).chain(&p).all(|v| v.is_finite()) && x.windows(2).all(|w| w[0] < w[1]), "invalid spline coordinates");
            spline.push(Spline { x, y, p });
        }
        ensure!(spline.windows(2).all(|w| w[0].x.last() <= w[1].x.first()), "overlapping spline sections");
        Ok(Some(Self { x: Vec::new(), y: Vec::new(), spline }))
    }

    pub fn value(&self, t: f64) -> f64 {
        if let Some(section) = self.spline.iter().find(|s| t <= *s.x.last().unwrap()).or_else(|| self.spline.last()) {
            if t <= section.x[0] {
                return section.y[0];
            }
            let n = section.x.len();
            if t >= section.x[n - 1] {
                return section.y[n - 1];
            }
            let i = section.x.partition_point(|x| *x < t).saturating_sub(1);
            let h = section.x[i + 1] - section.x[i];
            let b = (t - section.x[i]) / h;
            let a = 1.0 - b;
            // Native SS emotedriver 0x1002A9D2..0x1002AA69; p is the second derivative.
            return a * section.y[i] + b * section.y[i + 1] + ((a * a * a - a) * section.p[i] + (b * b * b - b) * section.p[i + 1]) * h * h / 6.0;
        }
        let n = self.x.len();
        let at = |v: &[f64], i: usize| v.get(i).copied().unwrap_or(0.0);
        if at(&self.x, 0) >= t {
            return at(&self.y, 0);
        }
        if at(&self.x, n - 1) <= t {
            return at(&self.y, n - 1);
        }
        let mut k = 0;
        while k + 6 < n && at(&self.x, k + 3) < t {
            k += 3;
        }
        let bezier = |v: &[f64], s: f64| {
            let u = 1.0 - s;
            u * u * u * at(v, k) + 3.0 * u * u * s * at(v, k + 1) + 3.0 * u * s * s * at(v, k + 2) + s * s * s * at(v, k + 3)
        };
        let (mut lo, mut hi) = (0.0, 1.0);
        for _ in 0..32 {
            let mid = (lo + hi) * 0.5;
            if bezier(&self.x, mid) < t {
                lo = mid;
            } else {
                hi = mid;
            }
        }
        bezier(&self.y, (lo + hi) * 0.5)
    }
}

/// 图层的内容是什么。
#[derive(Debug, Clone, PartialEq, Default)]
pub enum Source {
    #[default]
    None,
    /// 图（贴图的编号）。
    Icon(usize),
    /// 空白框：宽、高、原点。
    Blank([f64; 4]),
    /// 动作：角色、名字。
    Motion(String, String),
    /// 布局（`layout/…`，只是变换的框，不画）。
    Layout,
    /// 形状（`shape/…`，点形状是摇摆的根，不画）。
    Shape,
    /// Native 32-unit rectangular clipping source; never paints pixels.
    Clip,
}

/// `Frame` 已知的 `content.mask` 标志位掩码（其余位视为未知位并在检视报告中告警）。
pub const KNOWN_FRAME_MASK: i64 = 0x060A_FFFF;

/// 一个关键帧。
#[derive(Debug, Clone)]
pub struct Frame {
    pub time: f64,
    /// `content.mask` 原始位掩码（空帧为 0）。
    pub mask: i64,
    /// 没有内容。
    pub null: bool,
    /// 到下一帧之间插值。
    pub tween: bool,
    /// 插值的步长（0 = 连续）。
    pub step: f64,
    pub source: Source,
    pub blend: i64,
    pub origin: [f64; 2],
    pub color: [u32; 4],
    pub opacity: f64,
    pub coord: [f64; 3],
    pub flip: [bool; 2],
    pub angle: f64,
    pub zoom: [f64; 2],
    pub slant: [f64; 2],
    /// 缓动：坐标、不透明度 / 颜色、角度、缩放、倾斜、网格。
    pub coord_curve: Option<Curve>,
    pub color_curve: Option<Curve>,
    pub angle_curve: Option<Curve>,
    pub zoom_curve: Option<Curve>,
    pub slant_curve: Option<Curve>,
    pub mesh_curve: Option<Curve>,
    /// 贝塞尔面的 16 个点（空 = 不变形）。
    pub patch: Vec<[f64; 2]>,
    /// 子动作的时间差。
    pub offset: f64,
}

impl Frame {
    /// 返回 `content.mask` 中除已知标志位（[`KNOWN_FRAME_MASK`]）之外的未知位掩码。
    #[must_use]
    pub fn unknown_mask(&self) -> i64 {
        self.mask & !KNOWN_FRAME_MASK
    }
}

/// 图层。
#[derive(Debug, Clone)]
pub struct Layer {
    pub label: String,
    /// 在表里是第几个；0 是根。
    pub parent: usize,
    /// 0 图、1 形状、2 布局、3 动作、12 模板……
    pub kind: i64,
    pub shape: i64,
    /// 坐标的 y 放在第三个分量里。
    pub depth: bool,
    pub inherit: i64,
    pub stencil: i64,
    pub order: [i64; 4],
    pub mesh: i64,
    /// 网格带着子图层一起变：1 位置、2 角度、4 缩放、8 形状。
    pub sync: i64,
    pub division: f64,
    pub combine: bool,
    pub parameter: Option<usize>,
    pub composite: Vec<String>,
    pub frames: Vec<Frame>,
    /// 子动作不继承外层的不透明度、变换。
    pub independent: bool,
}

/// 变量 → 时间。
#[derive(Debug, Clone)]
pub struct Parameter {
    pub id: String,
    pub discrete: bool,
    pub begin: f64,
    pub end: f64,
    pub division: f64,
}

impl Parameter {
    pub fn time(&self, value: f64) -> f64 {
        if self.division <= 0.0 || self.begin == self.end {
            return 0.0;
        }
        let v = if self.discrete { value.trunc() } else { value };
        let v = v.clamp(self.begin.min(self.end), self.begin.max(self.end));
        (v - self.begin) * self.division / (self.end - self.begin)
    }
}

/// 动作。
#[derive(Debug, Clone)]
pub struct Motion {
    pub last: f64,
    /// 循环从哪里开始（负 = 不循环）。
    pub repeat: f64,
    pub layers: Vec<Layer>,
    /// 绘制次序：从什么时候开始、图层的编号（前面的在上面）。
    pub priority: Vec<(f64, Vec<usize>)>,
    pub parameters: Vec<Parameter>,
    pub parameter: Option<usize>,
}

/// 一张图。
#[derive(Debug, Clone)]
pub struct Icon {
    pub name: String,
    pub size: [f64; 2],
    pub origin: [f64; 2],
    /// 资源（像素）。
    pixel: Value,
    compress: String,
    palette: Option<Value>,
    atlas: Option<Atlas>,
    /// `icon` 字典中除标准字段（`pixel` / `width` / `height` / `originX` / `originY` / `compress`）之外的附加键值。
    pub extra: Vec<(String, Value)>,
}

/// Windows E-mote 图集中的矩形；`RGBA8` 资源按 BGRA 字节存储。
#[derive(Debug, Clone, Copy)]
struct Atlas {
    width: usize,
    height: usize,
    left: usize,
    top: usize,
    format: AtlasFormat,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AtlasFormat {
    Rgba8,
    Dxt5,
    Bc7,
    L8,
    A8L8,
}

/// 打开的模型。
#[derive(Debug)]
pub struct Model {
    pub objects: BTreeMap<String, BTreeMap<String, Motion>>,
    pub icons: Vec<Icon>,
    /// 总动作。
    pub base: Option<(String, String)>,
    pub metadata: Value,
}

/// 是不是动作文件。
pub fn is_motion(p: &Psb) -> bool {
    p.get("id").and_then(Value::as_str) == Some("motion") && p.get("object").is_some() && p.get("source").is_some()
}

impl Model {
    pub fn open(p: &Psb) -> Result<Self> {
        ensure!(is_motion(p), "{}", tr!("不是动作文件", "not a motion file"));
        let mut icons = Vec::new();
        let mut names: HashMap<String, usize> = HashMap::new();
        fn dict<'a>(v: &'a Value, what: &str) -> Result<&'a [(String, Value)]> {
            v.dict().with_context(|| trf!("动作文件的 {what} 不是字典", "{what} in the motion file is not a dictionary"))
        }
        for (set, s) in dict(need(&p.root, "source")?, "source")? {
            let texture = s.get("texture").filter(|v| !v.is_nil());
            for (key, v) in dict(need(s, "icon")?, "icon")? {
                let name = format!("{set}/{key}");
                let at = || trf!("图 {name}", "image {name}");
                let atlas = if v.get("pixel").is_none_or(Value::is_nil) {
                    let tex = texture.with_context(at)?;
                    let format = match string(tex, "type")?.as_str() {
                        "RGBA8" => AtlasFormat::Rgba8,
                        "DXT5" => AtlasFormat::Dxt5,
                        "BC7" => AtlasFormat::Bc7,
                        "L8" => AtlasFormat::L8,
                        "A8L8" => AtlasFormat::A8L8,
                        other => bail!("{}", trf!("图 {name} 的图集格式 {other} 暂不支持", "image {name} has unsupported atlas format {other}")),
                    };
                    let coord = |src: &Value, field: &str| -> Result<usize> {
                        let n = num(src, field)?;
                        ensure!(
                            n.is_finite() && (0.0..=MAX_SIDE).contains(&n) && n.fract() == 0.0,
                            "{}",
                            trf!("图 {name} 的 {field} 不是有效像素坐标", "image {name} has an invalid {field} pixel coordinate")
                        );
                        Ok(n as usize)
                    };
                    Some(Atlas { width: coord(tex, "width")?, height: coord(tex, "height")?, left: coord(v, "left")?, top: coord(v, "top")?, format })
                } else {
                    None
                };
                let pixel = need(if atlas.is_some() { texture.context("texture")? } else { v }, "pixel").with_context(at)?.clone();
                ensure!(p.resource(&pixel).is_some(), "{}", trf!("图 {name} 的像素不是资源块", "the pixels of image {name} are not a resource"));
                names.insert(name.clone(), icons.len());
                const ICON_STD_KEYS: [&str; 6] = ["pixel", "width", "height", "originX", "originY", "compress"];
                let extra = v.dict().unwrap_or_default().iter().filter(|(k, _)| !ICON_STD_KEYS.contains(&k.as_str())).cloned().collect();
                icons.push(Icon {
                    size: [num(v, "width").with_context(at)?, num(v, "height").with_context(at)?],
                    origin: [num(v, "originX").with_context(at)?, num(v, "originY").with_context(at)?],
                    pixel,
                    compress: if v.get("compress").is_some_and(|c| !c.is_nil()) { string(v, "compress").with_context(at)? } else { String::new() },
                    palette: v.get("pal").filter(|v| !v.is_nil()).cloned(),
                    atlas,
                    name,
                    extra,
                });
            }
        }
        let easing = match p.get("easing").filter(|v| !v.is_nil()) {
            Some(value) => value.list().context("easing is not a list")?,
            None => &[],
        };
        let mut objects = BTreeMap::new();
        for (chara, o) in dict(need(&p.root, "object")?, "object")? {
            let mut motions = BTreeMap::new();
            for (n, m) in dict(need(o, "motion")?, "motion")? {
                motions.insert(n.clone(), motion(m, &names, easing).with_context(|| trf!("动作 {chara}/{n}", "motion {chara}/{n}"))?);
            }
            objects.insert(chara.clone(), motions);
        }
        let metadata = p.get("metadata").cloned().unwrap_or(Value::Null);
        let base = match metadata.get("base").filter(|b| !b.is_nil()) {
            Some(b) => Some((string(b, "chara")?, string(b, "motion")?)),
            None => None,
        };
        let model = Self { objects, icons, base, metadata };
        // 子动作、总动作都要在。
        for (c, list) in &model.objects {
            for (n, m) in list {
                for l in &m.layers {
                    for f in &l.frames {
                        if let Source::Motion(sc, sn) = &f.source {
                            ensure!(
                                model.motion(sc, sn).is_some(),
                                "{}",
                                trf!("动作 {c}/{n} 引用的 {sc}/{sn} 不存在", "motion {c}/{n} refers to {sc}/{sn}, which does not exist")
                            );
                        }
                    }
                }
            }
        }
        if let Some((c, n)) = &model.base {
            ensure!(model.motion(c, n).is_some(), "{}", trf!("总动作 {c}/{n} 不存在", "the base motion {c}/{n} does not exist"));
        }
        Ok(model)
    }

    pub fn motion(&self, chara: &str, name: &str) -> Option<&Motion> {
        self.objects.get(chara)?.get(name)
    }

    /// 全部贴图（按图的次序）。
    pub fn textures(&self, p: &Psb, skip: usize) -> Result<Vec<Texture>> {
        self.icons.par_iter().map(|i| Ok(Texture::new(i.decode(p)?, true, skip))).collect()
    }

    /// 能看的：名字和怎么放。E-mote 是默认姿势和各条时间线；别的是各个动作。
    pub fn plays(&self) -> Vec<(String, Play)> {
        if let Some((c, m)) = &self.base {
            let mut out = vec![(tr!("默认姿势", "default pose").to_owned(), Play::Motion(c.clone(), m.clone()))];
            out.extend(control::timelines(&self.metadata).into_iter().enumerate().map(|(i, t)| (t, Play::Timeline(i))));
            return out;
        }
        let list = self.objects.iter().flat_map(|(c, l)| l.keys().map(move |m| (format!("{c}/{m}"), Play::Motion(c.clone(), m.clone()))));
        list.collect()
    }

    fn root<'a>(&'a self, play: &'a Play) -> Result<(&'a str, &'a str)> {
        let (c, m) = match play {
            Play::Motion(c, m) => (c, m),
            Play::Timeline(_) => self.base.as_ref().map(|b| (&b.0, &b.1)).context(tr!("没有总动作", "no base motion"))?,
        };
        Ok((c, m))
    }

    /// Puppet roots are driven by controller variables; standalone roots without
    /// controller timelines may instead contain an ordinary frame animation.
    fn motion_clock(&self, play: &Play) -> bool {
        let Play::Motion(c, m) = play else { return false };
        self.base.is_none() || (control::timelines(&self.metadata).is_empty() && self.motion(c, m).is_some_and(|motion| motion.parameter.is_none()))
    }

    /// 放多少帧（1/60 秒）；静止的是 1。
    pub fn length(&self, play: &Play) -> usize {
        match play {
            Play::Timeline(i) => control::length(&self.metadata, *i).max(1.0) as usize,
            Play::Motion(c, m) if self.motion_clock(play) => self.motion(c, m).map_or(1, |m| m.last.max(1.0) as usize),
            Play::Motion(..) => 1,
        }
    }
}

/// 放什么。
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Play {
    /// 角色、动作（E-mote 的总动作是静止的默认姿势）。
    Motion(String, String),
    /// 第几条时间线。
    Timeline(usize),
}

impl Icon {
    /// 解成 RGBA。
    pub fn decode(&self, p: &Psb) -> Result<texture::Image> {
        let b = p.resource(&self.pixel).with_context(|| self.name.clone())?;
        let [w, h] = self.size;
        ensure!(w >= 1.0 && h >= 1.0 && w <= MAX_SIDE && h <= MAX_SIDE, "{}: {w}×{h}", self.name);
        let (width, height) = (w as u32, h as u32);
        let need = width as usize * height as usize * 4;
        // Some RGBA models retain an unused pal field. Require a complete one-byte
        // pixel stream before using it; do not infer CI8 from the field alone.
        let indexed = self.indexed_pixels(b, need / 4);
        let mut px = if let Some(indices) = indexed {
            let palette = self.palette.as_ref().and_then(|v| p.resource(v)).context("missing E-mote palette resource")?;
            ensure!(!palette.is_empty() && palette.len() <= 1024 && palette.len().is_multiple_of(4), "invalid E-mote palette size");
            let mut out = Vec::with_capacity(need);
            for i in indices {
                let start = usize::from(i) * 4;
                out.extend_from_slice(palette.get(start..start + 4).context("E-mote palette index out of bounds")?);
            }
            out
        } else if let Some(a) = self.atlas {
            ensure!(
                a.left + width as usize <= a.width && a.top + height as usize <= a.height,
                "{}",
                trf!("图 {0} 超出图集范围", "image {0} runs outside its atlas", self.name)
            );
            match a.format {
                AtlasFormat::Rgba8 => {
                    ensure!(b.len() >= a.width * a.height * 4, "{}", trf!("图 {} 的图集像素不完整", "image {} has a truncated atlas", self.name));
                    let mut out = Vec::with_capacity(need);
                    for y in 0..height as usize {
                        let start = ((a.top + y) * a.width + a.left) * 4;
                        out.extend_from_slice(&b[start..start + width as usize * 4]);
                    }
                    out
                }
                AtlasFormat::Dxt5 => decode_dxt5_icon(b, a, width as usize, height as usize).with_context(|| self.name.clone())?,
                AtlasFormat::Bc7 => decode_bc7_icon(b, a, width as usize, height as usize).with_context(|| self.name.clone())?,
                AtlasFormat::L8 | AtlasFormat::A8L8 => decode_luminance_icon(b, a, width as usize, height as usize).with_context(|| self.name.clone())?,
            }
        } else {
            match self.compress.as_str() {
                "RL" => run_length(b, need).with_context(|| self.name.clone())?,
                "" => b.get(..need).with_context(|| self.name.clone())?.to_vec(),
                c => bail!("{}: {c}", self.name),
            }
        };
        // 像素是 BGRA。
        if self.atlas.is_none_or(|a| a.format == AtlasFormat::Rgba8) {
            px.as_chunks_mut::<4>().0.iter_mut().for_each(|c| c.swap(0, 2));
        }
        Ok(texture::Image { width, height, rgba: px })
    }

    /// Detect CI8 only when the entire byte stream has the declared pixel count.
    fn indexed_pixels(&self, data: &[u8], pixels: usize) -> Option<Vec<u8>> {
        if self.atlas.is_some() || self.palette.is_none() {
            return None;
        }
        match self.compress.as_str() {
            "RL" => run_length_units(data, pixels, 1).ok(),
            "" if data.len() == pixels => Some(data.to_vec()),
            _ => None,
        }
    }

    /// 将修改后的 RGBA 图片按原格式（未压缩 BGRA 或 `RL` 行程压缩）编码回 E-mote PSB 资源；
    /// 像素未变化时返回 `Ok(false)`，已写回时返回 `Ok(true)`。
    pub fn encode_into(&self, p: &mut Psb, img: &Image) -> Result<bool> {
        let [w, h] = self.size;
        ensure!(w >= 1.0 && h >= 1.0 && w <= MAX_SIDE && h <= MAX_SIDE, "{}: {w}×{h}", self.name);
        let (width, height) = (w as u32, h as u32);
        ensure!(
            (img.width, img.height) == (width, height),
            "{}",
            trf!("{}：E-mote 贴图尺寸不能变（应当是 {}×{}）", "{}: E-mote icon must keep its size ({}×{})", self.name, width, height)
        );
        let need = width as usize * height as usize * 4;
        ensure!(img.rgba.len() == need, "{}", tr!("像素数据和尺寸不匹配", "pixel data does not match the size"));
        let was = self.decode(p)?;
        if was.rgba == img.rgba {
            return Ok(false);
        }
        ensure!(
            self.indexed_pixels(p.resource(&self.pixel).context("missing E-mote pixels")?, need / 4).is_none(),
            "{}",
            trf!("{}：索引色贴图暂不支持修改写回", "{}: editing indexed-color textures is not supported", self.name)
        );
        let mut bgra = img.rgba.clone();
        bgra.as_chunks_mut::<4>().0.iter_mut().for_each(|c| c.swap(0, 2));
        if let Some(a) = self.atlas {
            ensure!(
                a.format == AtlasFormat::Rgba8,
                "{}",
                trf!("图 {} 所在的压缩或灰度图集暂不支持编辑写回", "image {} is in a compressed or luminance atlas that cannot be edited", self.name)
            );
            let slot = match &self.pixel {
                Value::Res(n) => p.resources.get_mut(*n as usize),
                Value::Extra(n) => p.extras.get_mut(*n as usize),
                _ => None,
            };
            let data = slot.with_context(|| trf!("动作文件缺少贴图资源 {}", "motion file missing icon resource {}", self.name))?;
            ensure!(
                a.left + width as usize <= a.width && a.top + height as usize <= a.height && data.len() >= a.width * a.height * 4,
                "{}",
                trf!("图 {0} 超出图集范围", "image {0} runs outside its atlas", self.name)
            );
            for y in 0..height as usize {
                let start = ((a.top + y) * a.width + a.left) * 4;
                let from = y * width as usize * 4;
                data[start..start + width as usize * 4].copy_from_slice(&bgra[from..from + width as usize * 4]);
            }
            return Ok(true);
        }
        let encoded = match self.compress.as_str() {
            "RL" => encode_run_length(&bgra),
            "" => bgra,
            c => bail!("{}", trf!("{}：不支持的 E-mote 压缩方式 {c}", "{}: unsupported E-mote compression {c}", self.name)),
        };
        let slot = match &self.pixel {
            Value::Res(n) => p.resources.get_mut(*n as usize),
            Value::Extra(n) => p.extras.get_mut(*n as usize),
            _ => None,
        };
        *slot.with_context(|| trf!("动作文件缺少贴图资源 {}", "motion file missing icon resource {}", self.name))? = encoded;
        Ok(true)
    }
}

/// Windows L8 是灰度，A8L8 每像素按亮度、Alpha 两字节排列。
fn decode_luminance_icon(data: &[u8], atlas: Atlas, width: usize, height: usize) -> Result<Vec<u8>> {
    let stride = if atlas.format == AtlasFormat::A8L8 { 2 } else { 1 };
    ensure!(
        atlas.left + width <= atlas.width && atlas.top + height <= atlas.height && data.len() >= atlas.width * atlas.height * stride,
        "{}",
        tr!("灰度图集数据不完整或图标越界", "truncated luminance atlas or icon outside its bounds")
    );
    let mut out = Vec::with_capacity(width * height * 4);
    for y in atlas.top..atlas.top + height {
        for x in atlas.left..atlas.left + width {
            let at = (y * atlas.width + x) * stride;
            let light = data[at];
            out.extend_from_slice(&[light, light, light, if stride == 2 { data[at + 1] } else { 255 }]);
        }
    }
    Ok(out)
}

/// 只解码与图标相交的 BC3/DXT5 4×4 块，避免为每个图标展开整张图集。
fn decode_dxt5_icon(data: &[u8], atlas: Atlas, width: usize, height: usize) -> Result<Vec<u8>> {
    let blocks_w = atlas.width.div_ceil(4);
    let blocks_h = atlas.height.div_ceil(4);
    ensure!(data.len() >= blocks_w * blocks_h * 16, "{}", tr!("DXT5 图集数据不完整", "truncated DXT5 atlas"));
    let mut out = vec![0u8; width * height * 4];
    for by in atlas.top / 4..(atlas.top + height).div_ceil(4) {
        for bx in atlas.left / 4..(atlas.left + width).div_ceil(4) {
            let offset = (by * blocks_w + bx) * 16;
            let mut rgba = [0u8; 64];
            bcdec_rs::bc3(&data[offset..offset + 16], &mut rgba, 16);
            for y in (by * 4).max(atlas.top)..((by + 1) * 4).min(atlas.top + height) {
                for x in (bx * 4).max(atlas.left)..((bx + 1) * 4).min(atlas.left + width) {
                    let src = ((y % 4) * 4 + x % 4) * 4;
                    let dst = ((y - atlas.top) * width + x - atlas.left) * 4;
                    out[dst..dst + 4].copy_from_slice(&rgba[src..src + 4]);
                }
            }
        }
    }
    Ok(out)
}

/// 只解码与图标相交的 BC7 4×4 块。
fn decode_bc7_icon(data: &[u8], atlas: Atlas, width: usize, height: usize) -> Result<Vec<u8>> {
    let blocks_w = atlas.width.div_ceil(4);
    let blocks_h = atlas.height.div_ceil(4);
    let need = blocks_w.checked_mul(blocks_h).and_then(|n| n.checked_mul(16)).context("BC7 atlas size overflow")?;
    ensure!(data.len() >= need, "{}", tr!("BC7 图集数据不完整", "truncated BC7 atlas"));
    let mut out = vec![0u8; width.checked_mul(height).and_then(|n| n.checked_mul(4)).context("BC7 icon size overflow")?];
    let mut rgba = [0u8; 64];
    for by in atlas.top / 4..(atlas.top + height).div_ceil(4) {
        for bx in atlas.left / 4..(atlas.left + width).div_ceil(4) {
            let offset = (by * blocks_w + bx) * 16;
            bcdec_rs::bc7(&data[offset..offset + 16], &mut rgba, 16);
            for y in (by * 4).max(atlas.top)..((by + 1) * 4).min(atlas.top + height) {
                for x in (bx * 4).max(atlas.left)..((bx + 1) * 4).min(atlas.left + width) {
                    let src = ((y % 4) * 4 + x % 4) * 4;
                    let dst = ((y - atlas.top) * width + x - atlas.left) * 4;
                    out[dst..dst + 4].copy_from_slice(&rgba[src..src + 4]);
                }
            }
        }
    }
    Ok(out)
}

/// 按 4 字节一组的行程压缩：高位为 1 的重复后面一组（低 7 位 + 3 次），否则照抄（低 7 位 + 1 组）。
fn run_length(b: &[u8], need: usize) -> Result<Vec<u8>> {
    run_length_units(b, need, 4)
}

/// CI8 uses byte runs; BGRA uses four-byte runs. CI8 must consume the exact stream.
fn run_length_units(b: &[u8], need: usize, unit: usize) -> Result<Vec<u8>> {
    let mut out = Vec::with_capacity(need);
    let mut at = 0;
    while out.len() < need {
        let c = usize::from(*b.get(at).context(tr!("压缩的像素不完整", "truncated pixels"))?);
        at += 1;
        let (from, times) = if c & 0x80 != 0 { (unit, (c & 0x7F) + 3) } else { ((c + 1) * unit, 1) };
        let s = b.get(at..at + from).context(tr!("压缩的像素不完整", "truncated pixels"))?;
        (0..times).for_each(|_| out.extend_from_slice(s));
        at += from;
    }
    if unit == 1 {
        ensure!(out.len() == need && at == b.len(), "indexed E-mote pixel length mismatch");
    }
    out.truncate(need);
    Ok(out)
}

/// `run_length` 的逆运算：将 4 字节对齐的 BGRA 像素流编码为 E-mote `RL` 行程压缩格式。
fn encode_run_length(bgra: &[u8]) -> Vec<u8> {
    let pixels = bgra.as_chunks::<4>().0;
    let mut out = Vec::with_capacity(bgra.len());
    let mut i = 0;
    while i < pixels.len() {
        let px = pixels[i];
        let mut run = 1usize;
        while i + run < pixels.len() && run < 130 && pixels[i + run] == px {
            run += 1;
        }
        if run >= 3 {
            out.push(0x80 | (run - 3) as u8);
            out.extend_from_slice(&px);
            i += run;
        } else {
            let start = i;
            while i < pixels.len() && i - start < 128 {
                if i + 2 < pixels.len() && pixels[i] == pixels[i + 1] && pixels[i] == pixels[i + 2] {
                    break;
                }
                i += 1;
            }
            let count = i - start;
            out.push((count - 1) as u8);
            for p in &pixels[start..i] {
                out.extend_from_slice(p);
            }
        }
    }
    out
}

/// 支持的图层种类：0 图、1 形状、2 布局、3 动作、7 裁剪、12 模板，以及原生语义已核对的 6、10、11。
const KINDS: [i64; 9] = [0, 1, 2, 3, 6, 7, 10, 11, 12];

fn motion(v: &Value, names: &HashMap<String, usize>, easing: &[Value]) -> Result<Motion> {
    let mut layers = vec![Layer {
        label: String::new(),
        parent: 0,
        kind: -1,
        shape: 0,
        depth: false,
        inherit: 0,
        stencil: 0,
        order: [0, 1, 2, 3],
        mesh: 0,
        sync: 0,
        division: 0.0,
        combine: false,
        parameter: None,
        composite: Vec::new(),
        frames: Vec::new(),
        independent: false,
    }];
    for l in list(v, "layer")? {
        layer(l, 0, names, &mut layers, easing)?;
    }
    // 种类 0 的是空的一帧。
    let mut priority = Vec::new();
    for f in list(v, "priority")? {
        if num(f, "type")? == 0.0 {
            continue;
        }
        let order: Vec<usize> = numbers(Some(need(f, "content")?)).into_iter().map(|n| n as usize + 1).collect();
        ensure!(order.iter().all(|n| *n < layers.len()), "{}", tr!("绘制次序里有不存在的图层", "the drawing order names a layer that does not exist"));
        priority.push((num(f, "time")?, order));
    }
    let mut parameters = Vec::new();
    for p in list(v, "parameter")? {
        parameters.push(Parameter {
            id: string(p, "id")?,
            discrete: num(p, "discretization")? != 0.0,
            begin: num(p, "rangeBegin")?,
            end: num(p, "rangeEnd")?,
            division: num(p, "division")?,
        });
    }
    let parameter = index(need(v, "parameterize")?)?;
    ensure!(parameter.is_none_or(|p| p < parameters.len()), "{}", tr!("动作的 parameterize 越界", "motion parameterize out of range"));
    Ok(Motion { last: num(v, "lastTime")?, repeat: num(v, "loopTime")?, layers, priority, parameters, parameter })
}

/// 编号（null 是没有）。
fn index(v: &Value) -> Result<Option<usize>> {
    if v.is_nil() {
        return Ok(None);
    }
    let n = v.as_int().and_then(|n| usize::try_from(n).ok());
    n.map(Some).with_context(|| trf!("动作文件的编号不对：{}", "bad index in the motion file: {}", v.to_text()))
}

fn layer(v: &Value, parent: usize, names: &HashMap<String, usize>, out: &mut Vec<Layer>, easing: &[Value]) -> Result<()> {
    let label = string(v, "label")?;
    let at = || trf!("图层 {label}", "layer {label}");
    let flag = |k: &str| num(v, k).map(|n| n != 0.0);
    let kind = num(v, "type").with_context(at)? as i64;
    ensure!(KINDS.contains(&kind), "{}", trf!("图层 {label} 的种类 {kind} 不支持", "layer {label} has unsupported type {kind}"));
    let order = numbers(Some(need(v, "transformOrder").with_context(at)?));
    ensure!(order.len() == 4, "{}", trf!("图层 {label} 的变换次序不是 4 项", "layer {label} transform order does not have 4 items"));
    let frames =
        list(v, "frameList").with_context(at)?.iter().map(|f| frame_with_easing(f, names, kind, easing).with_context(at)).collect::<Result<Vec<_>>>()?;
    let composite = match v.get("stencilCompositeMaskLayerList").filter(|x| !x.is_nil()) {
        Some(x) => x.list().with_context(at)?.iter().map(|s| s.as_str().map(str::to_owned).with_context(at)).collect::<Result<Vec<_>>>()?,
        None => Vec::new(),
    };
    // Windows 图集版省略不变形图层的 meshDivision；原版对应值为 10。
    let mesh = if kind == 3 { 0 } else { num(v, "meshTransform").with_context(at)? as i64 };
    let division = if mesh == 0 && v.get("meshDivision").is_none() { 10.0 } else { num(v, "meshDivision").with_context(at)? };
    let here = out.len();
    out.push(Layer {
        parent,
        kind,
        shape: optional(v, "shape").with_context(at)? as i64,
        depth: flag("coordinate").with_context(at)?,
        inherit: num(v, "inheritMask").with_context(at)? as i64,
        stencil: optional(v, "stencilType").with_context(at)? as i64,
        order: std::array::from_fn(|i| order.get(i).map_or(i as i64, |n| *n as i64)),
        // 子动作自己不变形。
        mesh,
        sync: optional(v, "meshSyncChildMask").with_context(at)? as i64,
        division,
        combine: flag("meshCombine").with_context(at)?,
        parameter: index(need(v, "parameterize").with_context(at)?).with_context(at)?,
        composite,
        frames,
        independent: optional(v, "motionIndependentLayerInherit").with_context(at)? != 0.0,
        label,
    });
    for c in list(v, "children")? {
        layer(c, here, names, out, easing)?;
    }
    Ok(())
}

/// 帧的内容：`src/图`、`blank/宽:高:原点x:原点y`、`motion/角色/动作`、`layout/…`、`shape/…`。认不出的报错。
fn source(s: &str, names: &HashMap<String, usize>) -> Result<Source> {
    if let Some(r) = s.strip_prefix("src/") {
        return names.get(r).map(|i| Source::Icon(*i)).with_context(|| trf!("找不到图 {r}", "image {r} not found"));
    }
    if let Some(r) = s.strip_prefix("blank/") {
        let n: Vec<f64> = r.split(':').map(str::parse).collect::<Result<_, _>>().with_context(|| s.to_owned())?;
        let bad = || trf!("空白框应当是 4 个数：{s}", "a blank box needs 4 numbers: {s}");
        return <[f64; 4]>::try_from(n).map(Source::Blank).map_err(|_| anyhow::anyhow!("{}", bad()));
    }
    if let Some((c, m)) = s.strip_prefix("motion/").and_then(|r| r.split_once('/')) {
        return Ok(Source::Motion(c.to_owned(), m.to_owned()));
    }
    if s == "layout" || s.starts_with("layout/") {
        return Ok(Source::Layout);
    }
    if s.starts_with("shape/") {
        return Ok(Source::Shape);
    }
    bail!("{}", trf!("无法识别帧内容 {s}", "unknown frame source {s}"))
}

/// Windows 图集模型把完整来源路径拆成 src（类别或资源组）与 icon（项名）。
/// `0x80000` 标记子动作；`blank` 和贴图资源组也采用这种写法。
fn frame_source(c: &Value, names: &HashMap<String, usize>, mask: i64, layer_kind: i64) -> Result<Source> {
    // Windows 转换器会删除布局和形状帧的 src，不论该帧还有没有坐标、角度等变换。
    if c.get("src").is_none() && mask & 0x80000 == 0 {
        match layer_kind {
            1 => return Ok(Source::Shape),
            2 => return Ok(Source::Layout),
            _ => {}
        }
    }
    let src = string(c, "src")?;
    if src == "clip" {
        ensure!(layer_kind == 7, "clip source requires layer type 7");
        return Ok(Source::Clip);
    }
    if mask & 0x80000 != 0 {
        if src.starts_with("motion/") {
            return source(&src, names);
        }
        let name = string(c, "icon")?;
        ensure!(
            !src.is_empty() && !src.contains('/') && !name.is_empty(),
            "{}",
            tr!("子动作引用的角色或动作名为空、格式不对", "invalid character or motion name in sub-motion reference")
        );
        return Ok(Source::Motion(src, name));
    }
    if src == "blank" {
        return source(&format!("blank/{}", string(c, "icon")?), names);
    }
    if src.contains('/') || src == "layout" {
        return source(&src, names);
    }
    source(&format!("src/{src}/{}", string(c, "icon")?), names)
}

/// 空的一帧。
fn empty(time: f64) -> Frame {
    Frame {
        time,
        mask: 0,
        null: true,
        tween: false,
        step: 0.0,
        source: Source::None,
        blend: 16,
        origin: [0.0; 2],
        color: [0xFF80_8080; 4],
        opacity: 255.0,
        coord: [0.0; 3],
        flip: [false; 2],
        angle: 0.0,
        zoom: [1.0; 2],
        slant: [0.0; 2],
        coord_curve: None,
        color_curve: None,
        angle_curve: None,
        zoom_curve: None,
        slant_curve: None,
        mesh_curve: None,
        patch: Vec::new(),
        offset: 0.0,
    }
}

#[cfg(test)]
fn frame(v: &Value, names: &HashMap<String, usize>, layer_kind: i64) -> Result<Frame> {
    frame_with_easing(v, names, layer_kind, &[])
}

fn frame_with_easing(v: &Value, names: &HashMap<String, usize>, layer_kind: i64, easing: &[Value]) -> Result<Frame> {
    let kind = num(v, "type")? as i64;
    let time = num(v, "time")?;
    let content = v.get("content").filter(|c| !c.is_nil());
    ensure!(kind == 0 || content.is_some(), "{}", trf!("第 {time} 帧没有内容", "frame at {time} has no content"));
    let Some(c) = content.filter(|_| kind != 0) else { return Ok(empty(time)) };
    let mask = num(c, "mask")? as i64;
    let has = |m: i64| mask & m != 0;
    // 位标着的项必须写了。
    let pair = |m: i64, a: &str, b: &str, d: f64| -> Result<[f64; 2]> { if has(m) { Ok([num(c, a)?, num(c, b)?]) } else { Ok([d, d]) } };
    let blend = if has(0x20000) { num(c, "bm")? as i64 } else { 16 };
    // 没写颜色的：乘 2 的模式是 0x80，否则是 0xFF。
    let plain = if blend & 0xF0 == 0 && has(0x20600) { 0xFFFF_FFFF } else { 0xFF80_8080 };
    let packed = |n: f64| (n as i64) as u32;
    let color = if has(0x200) {
        match need(c, "color")? {
            many @ (Value::List(_) | Value::Array(_)) => {
                let n = numbers(Some(many));
                ensure!(n.len() == 4, "{}", tr!("颜色应当是 4 个数", "colour needs 4 numbers"));
                std::array::from_fn(|i| n.get(i).map_or(plain, |v| packed(*v)))
            }
            _ => [packed(num(c, "color")?); 4],
        }
    } else {
        [plain; 4]
    };
    let tween = kind == 3;
    let curve = |m: i64, k: &str| if tween && has(m) { Curve::read_with_table(Some(need(c, k)?), easing) } else { Ok(None) };
    let (patch, mesh_curve) = if has(0x200_0000) {
        let mesh = need(c, "mesh")?;
        let points = numbers(Some(need(mesh, "bp")?));
        // 空的是不变形（样本里有）。
        ensure!(
            points.is_empty() || points.len() == 32,
            "{}",
            trf!("网格应当是 16 个点（写的是 {} 个数）", "a mesh needs 16 points ({} numbers given)", points.len())
        );
        (points.as_chunks::<2>().0.to_vec(), Curve::read_with_table(mesh.get("cc"), easing)?)
    } else {
        (Vec::new(), None)
    };
    let coord = if has(2) {
        let n = numbers(Some(need(c, "coord")?));
        ensure!(n.len() == 3, "{}", tr!("坐标应当是 3 个数", "coordinates need 3 numbers"));
        std::array::from_fn(|i| n.get(i).copied().unwrap_or_default())
    } else {
        [0.0; 3]
    };
    let offset = match c.get("motion").filter(|m| !m.is_nil()) {
        Some(m) => optional(m, "timeOffset")?,
        None => 0.0,
    };
    Ok(Frame {
        time,
        mask,
        null: false,
        tween,
        step: if tween && has(0x400_0000) { num(c, "ti")? } else { 0.0 },
        source: frame_source(c, names, mask, layer_kind)?,
        blend,
        origin: pair(1, "ox", "oy", 0.0)?,
        color,
        opacity: if has(0x400) { num(c, "opa")? } else { 255.0 },
        coord,
        flip: if has(0xC) { [optional(c, "fx")? != 0.0, optional(c, "fy")? != 0.0] } else { [false; 2] },
        angle: if has(0x10) { num(c, "angle")? } else { 0.0 },
        zoom: pair(0x60, "zx", "zy", 1.0)?,
        slant: pair(0x180, "sx", "sy", 0.0)?,
        coord_curve: curve(0x800, "ccc")?,
        angle_curve: curve(0x1000, "acc")?,
        zoom_curve: curve(0x2000, "zcc")?,
        slant_curve: curve(0x4000, "scc")?,
        color_curve: curve(0x8000, "occ")?,
        mesh_curve,
        patch,
        offset,
    })
}

// ------------------------------------------------------------ 画

/// 打开的文件：PSB 和模型。
#[derive(Debug)]
pub struct Package {
    pub psb: Arc<Psb>,
    pub model: Model,
}

/// 打开的文件的缓存：只留最近的一个。
type Kept = Option<(String, Arc<Package>)>;

pub fn cached(key: &str, read: impl FnOnce() -> Result<Arc<Psb>>) -> Result<Arc<Package>> {
    static KEPT: OnceLock<Mutex<Kept>> = OnceLock::new();
    let lock = || KEPT.get_or_init(Mutex::default).lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some((_, p)) = lock().as_ref().filter(|(k, _)| k == key) {
        return Ok(p.clone());
    }
    *lock() = None;
    let psb = read()?;
    let p = Arc::new(Package { model: Model::open(&psb)?, psb });
    *lock() = Some((key.to_owned(), p.clone()));
    Ok(p)
}

/// 一组画面的位置：左上角、大小（模型的像素）、缩放。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct View {
    pub left: f64,
    pub top: f64,
    pub width: f64,
    pub height: f64,
    pub scale: f64,
}

impl View {
    /// 包住全部顶点，缩到一边不超过 `max`。什么都不画、画面一边超过 8192 的（多半是坏数据）报错。
    fn of(draws: &[Vec<Draw>], max: u32) -> Result<Self> {
        let (mut lo, mut hi) = ([f64::MAX; 2], [f64::MIN; 2]);
        for p in draws.iter().flatten().filter(|d| !d.hidden).flat_map(|d| &d.points) {
            for k in 0..2 {
                lo[k] = lo[k].min(f64::from(p[k]));
                hi[k] = hi[k].max(f64::from(p[k]));
            }
        }
        ensure!(lo[0] < hi[0] && lo[1] < hi[1], "{}", tr!("没有画面", "nothing to draw"));
        let (left, top) = (lo[0].floor(), lo[1].floor());
        let (width, height) = (hi[0].ceil() - left, hi[1].ceil() - top);
        ensure!(
            width <= MAX_SIDE && height <= MAX_SIDE,
            "{}",
            trf!("画面有 {width}×{height} 大（超过 {MAX_SIDE}）", "the picture is {width}×{height} (over {MAX_SIDE})")
        );
        Ok(Self { left, top, width, height, scale: (f64::from(max) / width.max(height)).min(1.0) })
    }

    fn size(&self) -> (u32, u32) {
        let n = |v: f64| (v * self.scale).round().max(1.0) as u32;
        (n(self.width), n(self.height))
    }

    fn place(&self, draws: &mut [Draw]) {
        // emotedriver默认将场景缩到100列；取整让网格与并行光栅分段对齐。
        let cell = (self.width * self.scale / 100.0).round().max(1.0) as f32;
        for draw in draws {
            if draw.mosaic > 0.0 {
                draw.mosaic = cell;
            }
            for p in &mut draw.points {
                *p = [((f64::from(p[0]) - self.left) * self.scale) as f32, ((f64::from(p[1]) - self.top) * self.scale) as f32];
            }
        }
    }
}

/// 贴图能丢掉几级。
fn skip(scale: f64) -> usize {
    if scale > 0.0 && scale <= 0.5 { (1.0 / scale).log2().floor() as usize } else { 0 }
}

impl Package {
    /// 各帧的绘制：每 `step` 个引擎帧一张，共 `count` 张。
    pub(crate) fn draws_with_values(&self, play: &Play, step: usize, count: usize, values: &eval::Variables, task: &Task) -> Result<Vec<Vec<Draw>>> {
        let (chara, name) = self.model.root(play)?;
        let mut sim = control::Simulation::new(&self.model, play);
        sim.override_values(values);
        let mut out = Vec::with_capacity(count);
        let motion_clock = self.model.motion_clock(play);
        for n in 0..count {
            task.check()?;
            // Puppet roots stay at zero; standalone frame animations advance.
            let time = if motion_clock { (n * step) as f64 } else { 0.0 };
            let scene = eval::evaluate(&self.model, chara, name, time, sim.variables())?;
            for _ in 0..step {
                sim.step(&scene.shapes);
            }
            out.push(scene.draws);
        }
        Ok(out)
    }

    /// 一张静止的图；一边最大 `max` 像素。
    pub fn still(&self, play: &Play, max: u32, task: &Task) -> Result<Image> {
        self.still_with_values(play, &eval::Variables::new(), max, task)
    }

    /// 游戏差分配置覆盖表情变量后的静止画面。
    pub fn still_with_values(&self, play: &Play, values: &BTreeMap<String, f64>, max: u32, task: &Task) -> Result<Image> {
        let mut list = self.draws_with_values(play, 1, 1, values, task)?;
        if self.model.motion_clock(play) && self.model.length(play) > 1 && !list.iter().flatten().any(|draw| !draw.hidden && !draw.points.is_empty()) {
            // A fade-in animation can intentionally have no geometry at tick zero.
            // Pick a representative still; playback retains its original empty start.
            let tick = (self.model.length(play).min(7200) - 1) / 2;
            return self.sample_frames_with_values(play, values, max, &[tick], task)?.pop().context("animation still");
        }
        let view = View::of(&list, max)?;
        let textures = self.model.textures(&self.psb, skip(view.scale))?;
        let (w, h) = view.size();
        let mut draws = list.pop().unwrap_or_default();
        view.place(&mut draws);
        Ok(image(raster::render(w, h, &draws, &textures)?))
    }

    /// 各帧和每帧多少毫秒。长的少取些帧、缩小一些，免得占太多内存。
    pub fn frames(&self, play: &Play, max: u32, task: &Task) -> Result<(Vec<Image>, u32)> {
        self.frames_with_values(play, &eval::Variables::new(), max, task)
    }

    pub fn frames_with_values(&self, play: &Play, values: &BTreeMap<String, f64>, max: u32, task: &Task) -> Result<(Vec<Image>, u32)> {
        let (step, count) = self.sampling(play);
        self.frames_at(play, values, max, step, count, task)
    }

    /// 交互预览：保持动作总时长，减少长时间线的光栅化帧数。
    pub fn preview_frames(&self, play: &Play, max: u32, task: &Task) -> Result<(Vec<Image>, u32)> {
        self.preview_frames_with_values(play, &eval::Variables::new(), max, task)
    }

    /// 交互预览：在游戏配置的初始变量上播放时间线。
    pub fn preview_frames_with_values(&self, play: &Play, values: &BTreeMap<String, f64>, max: u32, task: &Task) -> Result<(Vec<Image>, u32)> {
        let (step, count) = self.preview_sampling(play);
        self.frames_at(play, values, max, step, count, task)
    }

    fn frames_at(&self, play: &Play, values: &eval::Variables, max: u32, step: usize, count: usize, task: &Task) -> Result<(Vec<Image>, u32)> {
        let list = self.draws_with_values(play, step, count, values, task)?;
        Ok((self.images_of_draws(list, max, task)?, (1000.0 * step as f64 / TICKS).round() as u32))
    }

    /// Render sorted, unique engine ticks while retaining only the requested scenes.
    /// Requests must contain 1..=64 increasing ticks, each below 7200; `max` is 1..=8192.
    /// Every intervening simulation tick is evaluated, including physics and variables.
    pub fn sample_frames_with_values(&self, play: &Play, values: &BTreeMap<String, f64>, max: u32, ticks: &[usize], task: &Task) -> Result<Vec<Image>> {
        ensure!((1..=8192).contains(&max), "invalid sample image size");
        ensure!(!ticks.is_empty() && ticks.len() <= 64, "sample requires 1..=64 ticks");
        ensure!(ticks.windows(2).all(|w| w[0] < w[1]) && ticks.last().is_some_and(|n| *n < 7200), "sample ticks must increase and be below 7200");
        ensure!(values.values().all(|v| v.is_finite()), "non-finite sample variable");
        let (chara, name) = self.model.root(play)?;
        let mut sim = control::Simulation::new(&self.model, play);
        sim.override_values(values);
        let mut list = Vec::with_capacity(ticks.len());
        let mut next = 0;
        let motion_clock = self.model.motion_clock(play);
        for tick in 0..=ticks[ticks.len() - 1] {
            task.check()?;
            let time = if motion_clock { tick as f64 } else { 0.0 };
            let scene = eval::evaluate(&self.model, chara, name, time, sim.variables())?;
            sim.step(&scene.shapes);
            if tick == ticks[next] {
                list.push(scene.draws);
                next += 1;
                if next == ticks.len() {
                    break;
                }
            }
        }
        self.images_of_draws(list, max, task)
    }

    /// Render up to 64 independent initial variable states using one texture decode.
    /// Images share the union view of the states, so their crop may differ from `still`.
    pub fn stills_with_values(&self, play: &Play, states: &[BTreeMap<String, f64>], max: u32, task: &Task) -> Result<Vec<Image>> {
        ensure!((1..=8192).contains(&max), "invalid batch image size");
        ensure!(!states.is_empty() && states.len() <= 64, "batch requires 1..=64 states");
        ensure!(states.iter().flat_map(BTreeMap::values).all(|v| v.is_finite()), "non-finite batch variable");
        let mut list = Vec::with_capacity(states.len());
        for values in states {
            task.check()?;
            list.extend(self.draws_with_values(play, 1, 1, values, task)?);
        }
        self.images_of_draws(list, max, task)
    }

    fn images_of_draws(&self, list: Vec<Vec<Draw>>, max: u32, task: &Task) -> Result<Vec<Image>> {
        let mut view = View::of(&list, max)?;
        let bytes = view.width * view.scale * view.height * view.scale * 4.0 * list.len() as f64;
        if bytes > f64::from(BUDGET) {
            view.scale *= (f64::from(BUDGET) / bytes).sqrt();
        }
        let textures = self.model.textures(&self.psb, skip(view.scale))?;
        let (w, h) = view.size();
        let mut out = Vec::with_capacity(list.len());
        for mut draws in list {
            task.check()?;
            view.place(&mut draws);
            out.push(image(raster::render(w, h, &draws, &textures)?));
        }
        Ok(out)
    }

    /// 导出使用全部引擎帧（60 fps）。
    pub fn sampling(&self, play: &Play) -> (usize, usize) {
        let n = self.model.length(play).min(7200);
        (1, n.max(1))
    }

    /// 预览按动作长度抽样，短动作保留 60 fps，长动作约 20–30 fps；极长动作限制在约 900 张图。
    /// 每次模拟仍逐个引擎帧推进，只减少昂贵的求值、光栅化和纹理上传。
    pub fn preview_sampling(&self, play: &Play) -> (usize, usize) {
        let n = self.model.length(play).min(7200);
        let step = if n <= 180 {
            1
        } else if n <= 600 {
            2
        } else {
            3.max(n.div_ceil(900))
        };
        (step, n.max(1).div_ceil(step))
    }
}

fn image(i: texture::Image) -> Image {
    Image { width: i.width, height: i.height, rgba: i.rgba }
}

/// 给人看的概要。
pub fn describe(m: &Model) -> Vec<String> {
    let motions = m.objects.values().map(BTreeMap::len).sum::<usize>();
    let (o, mo, i) =
        (vnab_core::log::noun(m.objects.len(), "objects"), vnab_core::log::noun(motions, "motions"), vnab_core::log::noun(m.icons.len(), "images"));
    let mut out = vec![trf!("角色 {} 个，动作 {} 个，图 {} 张", "{} {o}, {} {mo}, {} {i}", m.objects.len(), motions, m.icons.len())];
    if let Some((c, n)) = &m.base {
        out.push(trf!("总动作 {c}/{n}", "base motion {c}/{n}"));
    }
    out.extend(m.plays().into_iter().skip(1).map(|(n, p)| match p {
        Play::Timeline(_) => trf!("时间线 {n}", "timeline {n}"),
        Play::Motion(..) => trf!("动作 {n}", "motion {n}"),
    }));
    out
}

fn value_preview(v: &Value, max_chars: usize) -> (String, Option<String>) {
    match v {
        Value::Str(s) => {
            if s.chars().count() > max_chars {
                let head: String = s.chars().take(max_chars).collect();
                (format!("{head}…"), Some(trf!("共 {} 字符", "{} chars", s.chars().count())))
            } else {
                (s.clone(), None)
            }
        }
        Value::Dict(d) => {
            let keys: Vec<&str> = d.iter().take(12).map(|(k, _)| k.as_str()).collect();
            let suffix = if d.len() > 12 { ", …" } else { "" };
            let detail = format!("{{{}}}", keys.join(", ") + suffix);
            (trf!("{} 项字典", "{} entries", d.len()), Some(detail))
        }
        Value::List(l) => (trf!("{} 项列表", "{} items", l.len()), None),
        Value::Array(a) => (trf!("{} 项整数数组", "{} ints", a.len()), None),
        _ => {
            let s = v.to_text();
            if s.chars().count() > max_chars {
                let head: String = s.chars().take(max_chars).collect();
                (format!("{head}…"), Some(trf!("共 {} 字符", "{} chars", s.chars().count())))
            } else {
                (s, None)
            }
        }
    }
}

/// 生成 E-mote / M2 动作模型的结构化检视报告：
/// 包含时间线（`timelineControl` + 时间轴标记）、`Icon` 附加键、`metadata` 全量键（如 `mouthControl`）及未知 `Frame.mask` 标志位告警。
#[must_use]
pub fn inspect(m: &Model) -> vnab_core::inspect::InspectReport {
    use vnab_core::inspect::{InspectReport, MarkerKind, MetaSection, TimelineMarker};

    let mut rep = InspectReport::default();

    let mut invalid_coordinates = Vec::new();
    for (chara, motions) in &m.objects {
        for (name, motion) in motions {
            for layer in &motion.layers {
                for frame in &layer.frames {
                    if frame.coord.iter().any(|v| !v.is_finite()) {
                        invalid_coordinates.push(format!("{chara}/{name}/{}@{}", layer.label, frame.time));
                    }
                }
            }
        }
    }
    if !invalid_coordinates.is_empty() {
        let n = invalid_coordinates.len();
        rep.warnings.push(trf!("{n} 帧含 NaN/无限坐标，对应图层不参与绘制", "{n} frames contain NaN/infinite coordinates; affected layers are not drawn"));
        let mut section = MetaSection::new("invalid_coordinates", tr!("无效图层坐标", "Invalid layer coordinates"));
        for location in invalid_coordinates {
            section.push_warn(location, "NaN / Infinity", None);
        }
        rep.push_section(section);
    }
    let total_motions = m.objects.values().map(BTreeMap::len).sum::<usize>();
    let total_layers: usize = m.objects.values().flat_map(BTreeMap::values).map(|mo| mo.layers.len()).sum();
    let mut hdr = MetaSection::new("emote_header", "E-mote / Motion");
    hdr.push(tr!("角色（object）", "Objects"), m.objects.len().to_string());
    hdr.push(tr!("动作（motion）", "Motions"), total_motions.to_string());
    hdr.push(tr!("图层总数", "Total Layers"), total_layers.to_string());
    hdr.push(tr!("贴图（icon）", "Icons"), m.icons.len().to_string());
    if let Some((c, n)) = &m.base {
        hdr.push(tr!("总动作（base）", "Base Motion"), format!("{c}/{n}"));
    }
    rep.push_section(hdr);

    // 时间线（timelineControl）与独立动作时长/循环
    let mut tl_sec = MetaSection::new("timelines", tr!("时间线与动作", "Timelines & Motions"));
    let timelines = control::timelines(&m.metadata);
    for (idx, name) in timelines.iter().enumerate() {
        let ticks = control::length(&m.metadata, idx);
        let secs = ticks / TICKS;
        tl_sec.push(name.clone(), format!("{ticks:.0} ticks ({secs:.2}s)"));
        rep.markers.push(TimelineMarker {
            label: name.clone(),
            start_sec: 0.0,
            end_sec: Some(secs),
            start_sample: Some(0),
            end_sample: Some(ticks.max(0.0).round() as u64),
            kind: MarkerKind::Label,
        });
    }
    if timelines.is_empty() {
        for (chara, motions) in &m.objects {
            for (mname, mo) in motions {
                let secs = mo.last / TICKS;
                let label = format!("{chara}/{mname}");
                let val = if mo.repeat >= 0.0 {
                    format!("{:.0} ticks ({secs:.2}s, loop @ {:.0})", mo.last, mo.repeat)
                } else {
                    format!("{:.0} ticks ({secs:.2}s)", mo.last)
                };
                tl_sec.push(label.clone(), val);
                if mo.repeat >= 0.0 && mo.last > mo.repeat {
                    rep.markers.push(TimelineMarker {
                        label: format!("{label} loop"),
                        start_sec: mo.repeat / TICKS,
                        end_sec: Some(secs),
                        start_sample: Some(mo.repeat.round() as u64),
                        end_sample: Some(mo.last.round() as u64),
                        kind: MarkerKind::Loop,
                    });
                }
            }
        }
    }
    rep.push_section(tl_sec);

    // metadata 全量顶层键（如 mouthControl / base / timelineControl / parts / bust 等）
    if let Some(entries) = m.metadata.dict()
        && !entries.is_empty()
    {
        let mut md = MetaSection::new("metadata", tr!("模型元数据（metadata）", "Model Metadata (metadata)"));
        for (k, v) in entries {
            let (val, detail) = value_preview(v, 160);
            match detail {
                Some(d) => {
                    md.push_detail(k.clone(), val, d);
                }
                None => {
                    md.push(k.clone(), val);
                }
            }
        }
        rep.push_section(md);
    }

    // Icon 附加键
    let mut icon_sec = MetaSection::new("icon_extras", tr!("贴图附加字段（Icon）", "Icon Extra Fields"));
    for ic in &m.icons {
        if ic.extra.is_empty() {
            continue;
        }
        let summary = ic.extra.iter().map(|(k, v)| format!("{k}={}", value_preview(v, 64).0)).collect::<Vec<_>>().join(", ");
        icon_sec.push(ic.name.clone(), summary);
    }
    rep.push_section(icon_sec);

    // 扫描全部帧的未知 mask 位
    let mut unknown_bits: BTreeMap<i64, (usize, String)> = BTreeMap::new();
    for (chara, motions) in &m.objects {
        for (mname, mo) in motions {
            for layer in &mo.layers {
                for fr in &layer.frames {
                    let unk = fr.unknown_mask();
                    if unk != 0 {
                        unknown_bits.entry(unk).and_modify(|(cnt, _)| *cnt += 1).or_insert_with(|| (1, format!("{chara}/{mname}/{}@{}", layer.label, fr.time)));
                    }
                }
            }
        }
    }
    if !unknown_bits.is_empty() {
        let mut unk_sec = MetaSection::new("unknown", tr!("未知帧掩码位", "Unknown Frame Mask Bits"));
        for (bits, (cnt, first_loc)) in unknown_bits {
            let key = format!("0x{bits:X}");
            let val = trf!("{cnt} 帧（首次：{first_loc}）", "{cnt} frames (first: {first_loc})");
            unk_sec.push_warn(key.clone(), val.clone(), None);
            rep.warnings.push(trf!("E-mote 帧包含未知 mask 位 {key}：{val}", "E-mote frame has unknown mask bits {key}: {val}"));
        }
        rep.push_section(unk_sec);
    }

    rep
}

#[cfg(test)]
pub mod tests {
    use super::*;

    #[test]
    fn shared_splines_use_second_derivatives_and_select_sections() {
        let table =
            [Value::from_text("[{x: [0.0d, 0.5d, 1.0d], y: [0.0d, 0.25d, 1.0d], p: [2.0d, 2.0d, 2.0d]}, {x: [1.0d, 2.0d], y: [1.0d, 4.0d], p: [2.0d, 2.0d]}]")
                .unwrap()];
        let curve = Curve::read_with_table(Some(&Value::int(0)), &table).unwrap().unwrap();
        for t in [0.0, 0.125, 0.25, 0.5, 0.75, 1.0, 1.5, 2.0] {
            assert!((curve.value(t) - t * t).abs() < 1e-12);
        }
        assert_eq!(curve.value(-1.0), 0.0);
        assert_eq!(curve.value(3.0), 4.0);
        for invalid in ["[]", "[{x: [0, 1], y: [0, 1], p: [0]}]", "[{x: [0, 0], y: [0, 1], p: [0, 0]}]"] {
            assert!(Curve::read_with_table(Some(&Value::int(0)), &[Value::from_text(invalid).unwrap()]).is_err());
        }
    }

    #[test]
    fn shared_easing_indices_match_inline_curves_and_reject_invalid_references() {
        let inline = Value::from_text("{ x: [0.0d, 0.25d, 0.75d, 1.0d], y: [0.0d, 0.0d, 1.0d, 1.0d] }").unwrap();
        let table = [inline.clone()];
        let indexed = Curve::read_with_table(Some(&Value::int(0)), &table).unwrap().unwrap();
        let direct = Curve::read(Some(&inline)).unwrap().unwrap();
        for t in [0.0, 0.2, 0.5, 0.8, 1.0] {
            assert_eq!(indexed.value(t), direct.value(t));
        }
        for index in [-1, 1, i64::MAX] {
            assert!(Curve::read_with_table(Some(&Value::int(index)), &table).is_err());
        }
        assert!(Curve::read_with_table(Some(&Value::int(0)), &[]).is_err());
        assert!(Curve::read_with_table(Some(&Value::int(0)), &[Value::int(0)]).is_err());
        assert!(Curve::read_with_table(Some(&Value::Null), &[]).unwrap().is_none());
    }

    #[test]
    fn batch_stills_share_textures_and_match_independent_identical_states() {
        let p = Arc::new(sample());
        let pack = Package { model: Model::open(&p).unwrap(), psb: p };
        let task = Task::silent();
        let play = Play::Timeline(0);
        let state = BTreeMap::from([("x".into(), 3.0)]);
        let independent = pack.still_with_values(&play, &state, 32, &task).unwrap();
        let batch = pack.stills_with_values(&play, &[state.clone(), state], 32, &task).unwrap();
        for image in batch {
            assert_eq!((image.width, image.height, image.rgba), (independent.width, independent.height, independent.rgba.clone()));
        }
        assert!(pack.stills_with_values(&play, &[], 32, &task).is_err());
        assert!(pack.stills_with_values(&play, &vec![BTreeMap::new(); 65], 32, &task).is_err());
        assert!(pack.stills_with_values(&play, &[BTreeMap::new()], 8193, &task).is_err());
        assert!(pack.stills_with_values(&play, &[BTreeMap::from([("x".into(), f64::INFINITY)])], 32, &task).is_err());
    }

    #[test]
    fn sparse_samples_match_sequential_ticks_and_reject_unbounded_requests() {
        let p = Arc::new(sample());
        let pack = Package { model: Model::open(&p).unwrap(), psb: p };
        let task = Task::silent();
        let play = Play::Timeline(0);
        let values = BTreeMap::new();
        let ticks = [0, 10, 21];
        let sparse = pack.sample_frames_with_values(&play, &values, 32, &ticks, &task).unwrap();
        let (whole, _) = pack.frames_with_values(&play, &values, 32, &task).unwrap();
        // Both views enclose the same first and last moving positions.
        for (im, tick) in sparse.iter().zip(ticks) {
            assert_eq!((im.width, im.height, &im.rgba), (whole[tick].width, whole[tick].height, &whole[tick].rgba));
        }
        for invalid in [vec![], vec![1, 1], vec![2, 1], vec![7200], (0..65).collect()] {
            assert!(pack.sample_frames_with_values(&play, &values, 32, &invalid, &task).is_err());
        }
        assert!(pack.sample_frames_with_values(&play, &values, 0, &[0], &task).is_err());
        assert!(pack.sample_frames_with_values(&play, &BTreeMap::from([("x".into(), f64::NAN)]), 32, &[0], &task).is_err());
    }

    #[test]
    fn luminance_atlas_preserves_crop_and_alpha() {
        let mut atlas = Atlas { width: 3, height: 2, left: 1, top: 1, format: AtlasFormat::L8 };
        assert_eq!(decode_luminance_icon(&[1, 2, 3, 4, 5, 6], atlas, 2, 1).unwrap(), [5, 5, 5, 255, 6, 6, 6, 255]);
        atlas.format = AtlasFormat::A8L8;
        let data = [1, 11, 2, 22, 3, 33, 4, 44, 5, 55, 6, 66];
        assert_eq!(decode_luminance_icon(&data, atlas, 2, 1).unwrap(), [5, 5, 5, 55, 6, 6, 6, 66]);
        assert!(decode_luminance_icon(&data[..11], atlas, 2, 1).is_err());
        assert!(decode_luminance_icon(&data, atlas, 3, 1).is_err());
    }

    pub fn d(l: &[(&str, Value)]) -> Value {
        Value::Dict(l.iter().map(|(k, v)| ((*k).to_owned(), v.clone())).collect())
    }

    pub fn f(v: f64) -> Value {
        Value::Double(v)
    }

    pub fn list(v: &[f64]) -> Value {
        Value::List(v.iter().map(|n| f(*n)).collect())
    }

    pub fn layer_of(label: &str, kind: i64, frames: Vec<Value>, children: Vec<Value>, more: &[(&str, Value)]) -> Value {
        let mut v = vec![
            ("label", Value::str(label)),
            ("type", Value::int(kind)),
            ("children", Value::List(children)),
            ("frameList", Value::List(frames)),
            ("inheritMask", Value::int(33_556_476)),
            ("transformOrder", list(&[0.0, 3.0, 2.0, 1.0])),
            ("parameterize", Value::Null),
            ("coordinate", Value::int(0)),
            ("meshTransform", Value::int(0)),
            ("meshDivision", f(0.0)),
            ("meshCombine", Value::int(0)),
        ];
        v.retain(|x| more.iter().all(|m| m.0 != x.0));
        v.extend(more.iter().cloned());
        d(&v)
    }

    pub fn key(time: f64, kind: i64, content: &[(&str, Value)]) -> Value {
        d(&[("time", f(time)), ("type", Value::int(kind)), ("content", if kind == 0 { Value::Null } else { d(content) })])
    }

    /// 一个模型：一张 4×4 的红图（原点在中间），由变量 `x`（-10…10）从左移到右；上面一个动作引用它。
    pub fn sample() -> Psb {
        let red = [0x83u8, 0, 0, 255, 255].repeat(2);
        // 16 个像素：6 + 6 + 4。
        let pixel = [red.as_slice(), &[0x81, 0, 0, 255, 255]].concat();
        let content =
            |x: f64| vec![("mask", Value::int(3)), ("ox", f(0.0)), ("oy", f(0.0)), ("coord", list(&[x, 0.0, 0.0])), ("src", Value::str("src/body/a"))];
        let body = layer_of(
            "body",
            0,
            vec![key(0.0, 3, &content(-10.0)), key(60.0, 2, &content(10.0)), key(61.0, 0, &[])],
            Vec::new(),
            &[("parameterize", Value::int(0))],
        );
        let part = d(&[
            ("layer", Value::List(vec![body])),
            ("lastTime", f(61.0)),
            ("loopTime", f(-1.0)),
            ("parameterize", Value::Null),
            ("priority", Value::List(vec![d(&[("content", list(&[0.0])), ("time", f(0.0)), ("type", Value::int(1))])])),
            (
                "parameter",
                Value::List(vec![d(&[
                    ("id", Value::str("x")),
                    ("rangeBegin", f(-10.0)),
                    ("rangeEnd", f(10.0)),
                    ("division", f(60.0)),
                    ("discretization", Value::int(0)),
                ])]),
            ),
        ]);
        let call =
            layer_of("call", 3, vec![key(0.0, 2, &[("mask", Value::int(0x400)), ("opa", f(128.0)), ("src", Value::str("motion/part/m"))])], Vec::new(), &[]);
        let top = d(&[
            ("layer", Value::List(vec![call])),
            ("lastTime", f(61.0)),
            ("loopTime", f(-1.0)),
            ("parameterize", Value::Null),
            ("parameter", Value::List(Vec::new())),
            ("priority", Value::List(vec![d(&[("content", list(&[0.0])), ("time", f(0.0)), ("type", Value::int(1))])])),
        ]);
        let timeline = d(&[
            ("label", Value::str("move")),
            ("loopBegin", f(-1.0)),
            ("loopEnd", f(-1.0)),
            ("lastTime", f(22.0)),
            (
                "variableList",
                Value::List(vec![d(&[
                    ("label", Value::str("x")),
                    (
                        "frameList",
                        Value::List(vec![
                            key(0.0, 2, &[("value", f(0.0)), ("easing", f(0.0))]),
                            key(1.0, 2, &[("value", f(10.0)), ("easing", f(0.0))]),
                            key(22.0, 0, &[]),
                        ]),
                    ),
                ])]),
            ),
        ]);
        let icon = d(&[
            ("width", Value::int(4)),
            ("height", Value::int(4)),
            ("originX", f(2.0)),
            ("originY", f(2.0)),
            ("compress", Value::str("RL")),
            ("pixel", Value::Res(0)),
        ]);
        let mut p = Psb::new(
            3,
            d(&[
                ("id", Value::str("motion")),
                (
                    "metadata",
                    d(&[("base", d(&[("chara", Value::str("all")), ("motion", Value::str("top"))])), ("timelineControl", Value::List(vec![timeline]))]),
                ),
                ("object", d(&[("all", d(&[("motion", d(&[("top", top)]))])), ("part", d(&[("motion", d(&[("m", part)]))]))])),
                ("source", d(&[("body", d(&[("icon", d(&[("a", icon)]))]))])),
            ]),
        );
        p.resources = vec![pixel];
        p
    }

    #[test]
    fn autonomous_base_animations_advance_and_keep_the_empty_first_frame() {
        let psb = Arc::new(sample());
        let mut model = Model::open(&psb).unwrap();
        let (c, m) = model.base.clone().unwrap();
        model.metadata = Value::Dict(Vec::new());
        let root = model.objects.get_mut(&c).unwrap().get_mut(&m).unwrap();
        root.last = 10.0;
        let layer = root.layers.iter_mut().find(|layer| !layer.frames.is_empty()).unwrap();
        let mut visible = layer.frames[0].clone();
        visible.time = 1.0;
        layer.frames = vec![empty(0.0), visible];
        let pack = Package { psb, model };
        let play = Play::Motion(c, m);
        assert_eq!(pack.model.length(&play), 10);
        let still = pack.still(&play, 32, &Task::silent()).unwrap();
        assert!(still.rgba.chunks_exact(4).any(|p| p[3] != 0));
        let frames = pack.sample_frames_with_values(&play, &BTreeMap::new(), 32, &[0, 1, 9], &Task::silent()).unwrap();
        assert!(frames[0].rgba.chunks_exact(4).all(|p| p[3] == 0));
        assert!(frames[1..].iter().all(|im| im.rgba.chunks_exact(4).any(|p| p[3] != 0)));
    }

    #[test]
    fn opens_and_draws() {
        let p = Arc::new(sample());
        let pack = Package { model: Model::open(&p).unwrap(), psb: p };
        let plays = pack.model.plays();
        assert_eq!(plays.len(), 2);
        assert_eq!(plays[1], ("move".to_owned(), Play::Timeline(0)));
        let i = pack.still(&plays[0].1, 100, &Task::silent()).unwrap();
        assert_eq!((i.width, i.height, &i.rgba[..4]), (4, 4, &[255, 0, 0, 128][..]));
        // 时间线从 0 走到 10：画布包住全程。
        let (list, delay) = pack.frames(&plays[1].1, 100, &Task::silent()).unwrap();
        // 每个引擎帧都取（一秒 60 帧，每帧 17 ms）。
        assert_eq!((list.len(), delay, list[0].width, list[0].height), (22, 17, 14, 4));
        let alpha = |i: &Image, x: usize| i.rgba[x * 4 + 3];
        assert_eq!((alpha(&list[0], 1), alpha(&list[0], 12)), (128, 0));
        assert_eq!((alpha(&list[20], 1), alpha(&list[20], 12)), (0, 128));
        assert!(!describe(&pack.model).is_empty());
    }

    #[test]
    #[ignore = "real logo model via VNAB_EMOTE_LOGO; all actions and engine frames"]
    fn sanoba_logo_all_frames() -> Result<()> {
        let path = std::env::var_os("VNAB_EMOTE_LOGO").context("logo path")?;
        let psb = Arc::new(Psb::parse(&std::fs::read(path)?)?);
        let model = Model::open(&psb)?;
        let clips = model.objects.values().flat_map(|v| v.values()).flat_map(|m| &m.layers).filter(|l| l.kind == 7).count();
        ensure!(clips > 0, "no clipping layers checked");
        let package = Package { model, psb };
        let mut total = 0;
        let mut opaque = 0;
        let mut animated = 0;
        let plays = package.model.plays();
        ensure!(!plays.is_empty(), "no logo actions");
        for (name, play) in &plays {
            let still = package.still(play, 192, &Task::silent()).with_context(|| format!("logo still {name}"))?;
            ensure!(still.rgba.len() == still.width as usize * still.height as usize * 4, "invalid logo still pixels");
            let (frames, _) = package.frames(play, 192, &Task::silent())?;
            ensure!(frames.len() == package.model.length(play), "logo frame sampling skipped engine ticks");
            let mut hashes = std::collections::BTreeSet::new();
            for frame in &frames {
                ensure!(frame.rgba.len() == frame.width as usize * frame.height as usize * 4, "invalid logo pixels");
                opaque += usize::from(frame.rgba.chunks_exact(4).any(|p| p[3] != 0));
                hashes.insert(frame.rgba.iter().fold(0u64, |h, b| h.wrapping_mul(16777619) ^ u64::from(*b)));
            }
            animated += usize::from(hashes.len() > 1);
            total += frames.len();
            if let Some(dir) = std::env::var_os("VNAB_EMOTE_LOGO_OUT") {
                let dir = std::path::PathBuf::from(dir);
                std::fs::create_dir_all(&dir)?;
                let safe_name = name.replace(['/', '\\', ':'], "_");
                image::save_buffer(dir.join(format!("{safe_name}-still.png")), &still.rgba, still.width, still.height, image::ColorType::Rgba8)?;
                for (label, index) in [("first", 0), ("middle", frames.len() / 2), ("last", frames.len() - 1)] {
                    let frame = &frames[index];
                    let name = name.replace(['/', '\\', ':'], "_");
                    image::save_buffer(dir.join(format!("{name}-{label}.png")), &frame.rgba, frame.width, frame.height, image::ColorType::Rgba8)?;
                }
            }
            println!("LOGO_ACTION {name} frames={} distinct={}", frames.len(), hashes.len());
        }
        ensure!(opaque > 0 && animated > 0, "logo never became visible/animated");
        println!("LOGO_PASS actions={} clipping_layers={clips} frames={total} opaque={opaque} animated={animated}", plays.len());
        Ok(())
    }

    /// 样本：都打得开、都有画面；时间线放得出来，画面在动。
    #[test]
    #[ignore = "需要样本游戏"]
    fn samples_play() {
        let dump = std::env::var_os("VNAB_KRKR_DUMP").map(std::path::PathBuf::from);
        for root in crate::samples::games() {
            let Ok(g) = crate::game::Game::open(Some(root.clone()), None) else { continue };
            for (a, i) in g.members().into_values() {
                let Ok(arc) = g.archive(a) else { continue };
                let name = arc.entries[i].name.clone();
                if crate::game::ext_of(&name) != "psb" || arc.entries[i].size < 65536 {
                    continue;
                }
                let psb = Arc::new(Psb::parse(&arc.read(i).unwrap()).unwrap());
                if !is_motion(&psb) {
                    continue;
                }
                let at = std::time::Instant::now();
                let p = Package { model: Model::open(&psb).unwrap_or_else(|e| panic!("{name}: {e:#}")), psb };
                let plays = p.model.plays();
                let i = p.still(&plays[0].1, 1024, &Task::silent()).unwrap_or_else(|e| panic!("{name}: {e:#}"));
                println!("{name}: {} 项 {}×{} {:.1?}", plays.len(), i.width, i.height, at.elapsed());
                for (n, play) in plays.iter().skip(1).filter(|(n, _)| n.ends_with('0') || n.contains("loop")).take(3) {
                    let at = std::time::Instant::now();
                    let (list, delay) = p.frames(play, 600, &Task::silent()).unwrap_or_else(|e| panic!("{name} {n}: {e:#}"));
                    let moved = list.windows(2).filter(|w| w[0] != w[1]).count();
                    println!("  {n}: {} 帧 每帧 {delay} ms {}×{} 动 {moved} {:.1?}", list.len(), list[0].width, list[0].height, at.elapsed());
                    if let Some(d) = dump.as_ref().filter(|_| name.contains("外着") || name.contains("制服")) {
                        for k in [0, list.len() / 4, list.len() / 2, list.len() * 3 / 4] {
                            crate::fsx::write(&d.join(format!("{name}-{n}-{k:04}.png")), &crate::images::to_png(&list[k]).unwrap()).unwrap();
                        }
                    }
                }
            }
        }
    }

    /// 缺件、认不出、不支持的都报错。
    #[test]
    fn broken_models() {
        use crate::psb::Step;
        let key = |k: &str| Step::Key(k.to_owned());
        let edit = |path: &[Step], v: Value| {
            let mut p = sample();
            *p.root.pick_mut(path).unwrap() = v;
            Model::open(&p)
        };
        assert!(Model::open(&sample()).is_ok());
        let icon = [key("source"), key("body"), key("icon"), key("a")];
        // 没有像素（贴图集）、缺宽度。
        assert!(edit(&[&icon[..], &[key("pixel")]].concat(), Value::Null).is_err());
        assert!(edit(&[&icon[..], &[key("width")]].concat(), Value::str("x")).is_err());
        let call = [key("object"), key("all"), key("motion"), key("top"), key("layer"), Step::At(0)];
        let src = [&call[..], &[key("frameList"), Step::At(0), key("content"), key("src")]].concat();
        // 引用的子动作不在、认不出的内容、找不到的图、坏的空白框。
        for s in ["motion/part/none", "what/x", "src/body/none", "blank/1:2"] {
            assert!(edit(&src, Value::str(s)).is_err(), "{s}");
        }
        assert!(edit(&src, Value::str("layout/x")).is_ok());
        // 不支持的图层种类、缺必须的键。
        assert!(edit(&[&call[..], &[key("type")]].concat(), Value::int(9)).is_err());
        assert!(edit(&[&call[..], &[key("label")]].concat(), Value::Null).is_err());
        // 模式6已核实为马赛克；7仍不支持，不能默默当普通图层。
        let part = [key("object"), key("part"), key("motion"), key("m"), key("layer"), Step::At(0), key("frameList"), Step::At(0), key("content")];
        for mode in [6, 7] {
            let mut p = sample();
            if let Some(Value::Dict(d)) = p.root.pick_mut(&part) {
                d.push(("bm".into(), Value::int(mode)));
                for (k, v) in d.iter_mut() {
                    if k == "mask" {
                        *v = Value::int(3 | 0x20000);
                    }
                }
            }
            let p = Arc::new(p);
            let pack = Package { model: Model::open(&p).unwrap(), psb: p };
            let image = pack.still(&Play::Motion("all".into(), "top".into()), 100, &Task::silent());
            assert_eq!(image.is_ok(), mode == 6, "blend {mode}: {image:?}");
        }
    }

    #[test]
    fn small_parts() {
        assert_eq!(run_length(&[0x80, 1, 2, 3, 4, 0, 5, 6, 7, 8], 16).unwrap(), [1, 2, 3, 4, 1, 2, 3, 4, 1, 2, 3, 4, 5, 6, 7, 8]);
        assert!(run_length(&[0x80, 1], 16).is_err());
        let c = Curve { x: vec![0.0, 0.25, 0.75, 1.0], y: vec![0.0, 0.0, 1.0, 1.0], ..Curve::default() };
        assert!((c.value(0.5) - 0.5).abs() < 1e-6 && c.value(0.25) < 0.25 && c.value(2.0) == 1.0);
        let p = Parameter { id: String::new(), discrete: true, begin: -30.0, end: 30.0, division: 60.0 };
        assert_eq!((p.time(0.9), p.time(-99.0), p.time(99.0)), (30.0, 0.0, 60.0));
    }

    #[test]
    fn windows_layout_and_shape_frames_restore_omitted_sources() {
        let names = HashMap::new();
        for mask in [0, 2, 18] {
            let mut content = vec![("mask", Value::int(mask))];
            if mask & 2 != 0 {
                content.push(("coord", Value::List(vec![Value::int(0), Value::int(100), Value::int(0)])));
            }
            if mask & 16 != 0 {
                content.push(("angle", Value::int(-8)));
            }
            let layout = frame(&key(0.0, 2, &content), &names, 2).unwrap();
            assert_eq!(layout.source, Source::Layout);
        }
        let shape = frame(&key(0.0, 2, &[("mask", Value::int(0))]), &names, 1).unwrap();
        assert_eq!(shape.source, Source::Shape);
        for kind in [0, 3, 6] {
            let incomplete = frame(&key(0.0, 2, &[("mask", Value::int(0))]), &names, kind);
            assert!(format!("{:#}", incomplete.unwrap_err()).contains("src"));
        }
        let submotion = frame(&key(0.0, 2, &[("mask", Value::int(0x80000))]), &names, 2);
        assert!(format!("{:#}", submotion.unwrap_err()).contains("src"));
    }

    #[test]
    fn mesh_division_defaults_only_when_mesh_is_disabled() {
        let mut value = layer_of("layout", 2, vec![key(0.0, 2, &[("mask", Value::int(0))])], Vec::new(), &[]);
        let Value::Dict(fields) = &mut value else { panic!("layer must be a dictionary") };
        fields.retain(|(name, _)| name != "meshDivision");
        let mut layers = Vec::new();
        layer(&value, 0, &HashMap::new(), &mut layers, &[]).unwrap();
        assert_eq!(layers[0].division, 10.0);

        let Value::Dict(fields) = &mut value else { unreachable!() };
        let Some((_, mesh)) = fields.iter_mut().find(|(name, _)| name == "meshTransform") else { panic!("meshTransform missing") };
        *mesh = Value::int(1);
        assert!(format!("{:#}", layer(&value, 0, &HashMap::new(), &mut Vec::new(), &[]).unwrap_err()).contains("meshDivision"));

        let Value::Dict(fields) = &mut value else { unreachable!() };
        let Some((_, mesh)) = fields.iter_mut().find(|(name, _)| name == "meshTransform") else { panic!("meshTransform missing") };
        *mesh = Value::int(0);
        fields.push(("meshDivision".into(), Value::str("bad")));
        assert!(format!("{:#}", layer(&value, 0, &HashMap::new(), &mut Vec::new(), &[]).unwrap_err()).contains("meshDivision"));
    }

    #[test]
    fn submotion_mask_accepts_full_and_split_references() {
        let names = HashMap::new();
        let full = frame(
            &key(0.0, 2, &[("mask", Value::int(0x80001)), ("src", Value::str("motion/part/m")), ("ox", Value::int(0)), ("oy", Value::int(0))]),
            &names,
            3,
        )
        .unwrap();
        let split = frame(&key(0.0, 2, &[("mask", Value::int(0x80000)), ("src", Value::str("part")), ("icon", Value::str("m"))]), &names, 3).unwrap();
        assert_eq!(full.source, Source::Motion("part".into(), "m".into()));
        assert_eq!(split.source, full.source);
        assert_eq!(split.unknown_mask(), 0);
        let no_icon = frame(&key(0.0, 2, &[("mask", Value::int(0x80000)), ("src", Value::str("part"))]), &names, 3);
        assert!(format!("{:#}", no_icon.unwrap_err()).contains("icon"));

        let mut psb = sample();
        let path = [
            crate::psb::Step::Key("object".into()),
            crate::psb::Step::Key("all".into()),
            crate::psb::Step::Key("motion".into()),
            crate::psb::Step::Key("top".into()),
            crate::psb::Step::Key("layer".into()),
            crate::psb::Step::At(0),
            crate::psb::Step::Key("frameList".into()),
            crate::psb::Step::At(0),
            crate::psb::Step::Key("content".into()),
        ];
        {
            let Some(Value::Dict(content)) = psb.root.pick_mut(&path) else { panic!("sample call frame missing") };
            for (k, v) in content.iter_mut() {
                if k == "mask" {
                    *v = Value::int(0x8_0400);
                } else if k == "src" {
                    *v = Value::str("part");
                }
            }
            content.push(("icon".into(), Value::str("m")));
        }
        let model = Model::open(&psb).unwrap();
        assert!(inspect(&model).warnings.iter().all(|warning| !warning.contains("0x80000")));
        {
            let Some(Value::Dict(content)) = psb.root.pick_mut(&path) else { panic!("sample call frame missing") };
            let Some((_, icon)) = content.iter_mut().find(|(k, _)| k == "icon") else { panic!("sample icon missing") };
            *icon = Value::str("missing");
        }
        assert!(format!("{:#}", Model::open(&psb).unwrap_err()).contains("part/missing"));
    }

    #[test]
    fn split_blank_and_atlas_icon_sources_resolve() {
        let names = HashMap::from([("tex/21".to_owned(), 7usize)]);
        let blank = frame(&key(0.0, 2, &[("mask", Value::int(0)), ("src", Value::str("blank")), ("icon", Value::str("32:32:16:16"))]), &names, 0).unwrap();
        assert_eq!(blank.source, Source::Blank([32.0, 32.0, 16.0, 16.0]));
        let icon =
            frame(&key(0.0, 2, &[("mask", Value::int(0x20000)), ("bm", Value::int(0)), ("src", Value::str("tex")), ("icon", Value::str("21"))]), &names, 0)
                .unwrap();
        assert_eq!(icon.source, Source::Icon(7));
        assert!(frame(&key(0.0, 2, &[("mask", Value::int(0)), ("src", Value::str("tex")), ("icon", Value::str("missing"))]), &names, 0).is_err());
    }

    #[test]
    fn indexed_icons_decode_palette_alpha_and_reject_invalid_resources_or_edits() {
        for compressed in [false, true] {
            let mut psb = sample();
            let mut icon = Model::open(&psb).unwrap().icons[0].clone();
            icon.pixel = Value::Res(0);
            icon.palette = Some(Value::Res(psb.resources.len() as u32));
            icon.size = [4., 4.];
            icon.atlas = None;
            icon.compress = if compressed { "RL" } else { "" }.into();
            psb.resources.push(vec![10, 20, 30, 0, 40, 50, 60, 200]);
            psb.resources[0] = if compressed { vec![0x8d, 1] } else { vec![1; 16] };
            let decoded = icon.decode(&psb).unwrap();
            let mut img = Image { width: decoded.width, height: decoded.height, rgba: decoded.rgba };
            assert_eq!(img.rgba, [60, 50, 40, 200].repeat(16));
            assert!(!icon.encode_into(&mut psb, &img).unwrap());
            let before = psb.resources.clone();
            img.rgba[0] = 0;
            assert!(icon.encode_into(&mut psb, &img).is_err());
            assert_eq!(psb.resources, before);
            let pal = psb.resources.last_mut().unwrap();
            pal.truncate(4);
            assert!(icon.decode(&psb).unwrap_err().to_string().contains("index out of bounds"));
            psb.resources.last_mut().unwrap().push(1);
            assert!(icon.decode(&psb).is_err());
            psb.resources[0] = vec![0x8d];
            assert!(icon.decode(&psb).is_err());
        }
        // Literal indices preserve alpha, including transparent palette entries.
        let mut psb = sample();
        let mut icon = Model::open(&psb).unwrap().icons[0].clone();
        icon.pixel = Value::Res(0);
        icon.palette = Some(Value::Res(psb.resources.len() as u32));
        psb.resources.push(vec![10, 20, 30, 0, 40, 50, 60, 200]);
        psb.resources[0] = std::iter::once(15).chain((0..16).map(|i| i % 2)).collect();
        assert_eq!(&icon.decode(&psb).unwrap().rgba[..8], &[30, 20, 10, 0, 60, 50, 40, 200]);
        // An unused palette on BGRA must not change existing RGBA rendering.
        let plain = sample();
        let mut rgba_icon = Model::open(&plain).unwrap().icons[0].clone();
        let expected = rgba_icon.decode(&plain).unwrap();
        rgba_icon.palette = Some(Value::Res(9999));
        assert_eq!(rgba_icon.decode(&plain).unwrap(), expected);
        assert!(run_length_units(&[0x8d, 1, 0], 16, 1).is_err());
        assert!(run_length_units(&[0x8e, 1], 16, 1).is_err());
    }

    #[test]
    fn icon_encode_into_raw_and_rl_round_trips() {
        // RL 行程编码往返：包含超长重复段（>130 像素）与混合字面量段（>128 像素）。
        let mut mixed = Vec::new();
        for _ in 0..145 {
            mixed.extend_from_slice(&[10, 20, 30, 255]);
        }
        for i in 0..140u8 {
            mixed.extend_from_slice(&[i, i.wrapping_mul(3), 99, 200]);
        }
        let encoded_rl = encode_run_length(&mixed);
        assert_eq!(run_length(&encoded_rl, mixed.len()).unwrap(), mixed);

        // 通过 Model::open + Icon::encode_into 写回真实 E-mote PSB（含 raw 与 RL 两种压缩）。
        for compress in ["", "RL"] {
            let mut psb = sample();
            if let Some(Value::Dict(d)) = psb.root.pick_mut(&[
                crate::psb::Step::Key("source".into()),
                crate::psb::Step::Key("body".into()),
                crate::psb::Step::Key("icon".into()),
                crate::psb::Step::Key("a".into()),
            ]) {
                d.retain(|(k, _)| k != "compress");
                if !compress.is_empty() {
                    d.push(("compress".into(), Value::str(compress)));
                }
            }
            if compress.is_empty() {
                let raw0 = run_length(&psb.resources[0], 4 * 4 * 4).unwrap();
                psb.resources[0] = raw0;
            }
            let model = Model::open(&psb).unwrap();
            let icon = model.icons.iter().find(|ic| ic.name == "body/a").unwrap();
            let orig = icon.decode(&psb).unwrap();
            assert!(!icon.encode_into(&mut psb, &Image { width: orig.width, height: orig.height, rgba: orig.rgba.clone() }).unwrap());
            let mut edited = orig.rgba.clone();
            edited[0] ^= 0x77;
            edited[2] ^= 0x33;
            let new_img = Image { width: orig.width, height: orig.height, rgba: edited.clone() };
            assert!(icon.encode_into(&mut psb, &new_img).unwrap());
            let rebuilt = Psb::parse(&psb.build().unwrap()).unwrap();
            let decoded = Model::open(&rebuilt).unwrap().icons.iter().find(|ic| ic.name == "body/a").unwrap().decode(&rebuilt).unwrap();
            assert_eq!(decoded.rgba, edited);
        }
    }

    #[test]
    fn atlas_icons_crop_and_write_only_their_rectangle() {
        let mut psb = sample();
        let mut raw = run_length(&psb.resources[0], 4 * 4 * 4).unwrap();
        // 单独构造半透明像素，不依赖通用 sample() 的 Alpha 默认值。
        raw[3] = 128;
        let mut atlas = vec![0x35; 8 * 8 * 4];
        for y in 0..4 {
            atlas[((y + 1) * 8 + 2) * 4..((y + 1) * 8 + 6) * 4].copy_from_slice(&raw[y * 16..(y + 1) * 16]);
        }
        psb.resources[0] = atlas.clone();
        if let Some(Value::Dict(source)) = psb.root.pick_mut(&[crate::psb::Step::Key("source".into()), crate::psb::Step::Key("body".into())]) {
            source.push(("texture".into(), d(&[("width", Value::int(8)), ("height", Value::int(8)), ("type", Value::str("RGBA8")), ("pixel", Value::Res(0))])));
        }
        if let Some(Value::Dict(icon)) = psb.root.pick_mut(&[
            crate::psb::Step::Key("source".into()),
            crate::psb::Step::Key("body".into()),
            crate::psb::Step::Key("icon".into()),
            crate::psb::Step::Key("a".into()),
        ]) {
            icon.retain(|(k, _)| k != "pixel" && k != "compress");
            icon.extend([("left".into(), Value::int(2)), ("top".into(), Value::int(1))]);
        }
        let model = Model::open(&psb).unwrap();
        let icon = &model.icons[0];
        let orig = icon.decode(&psb).unwrap();
        assert_eq!(orig.rgba[0..4], [255, 0, 0, 128]);
        let mut edited = orig.rgba.clone();
        edited[0..4].copy_from_slice(&[4, 5, 6, 7]);
        assert!(icon.encode_into(&mut psb, &Image { width: 4, height: 4, rgba: edited.clone() }).unwrap());
        let first = (1 * 8 + 2) * 4;
        assert_eq!(&psb.resources[0][..first], &atlas[..first]);
        assert_eq!(&psb.resources[0][first + 4..], &atlas[first + 4..]);
        let rebuilt = Psb::parse(&psb.build().unwrap()).unwrap();
        let decoded = Model::open(&rebuilt).unwrap().icons[0].decode(&rebuilt).unwrap();
        assert_eq!(decoded.rgba, edited);
    }

    #[test]
    fn dxt5_atlas_decodes_unaligned_icon_rectangle() {
        let block = vnab_model::bcn::bc3(&[[255, 0, 0, 255]; 16]);
        let data = block.repeat(4);
        let atlas = Atlas { width: 8, height: 8, left: 3, top: 2, format: AtlasFormat::Dxt5 };
        let cropped = decode_dxt5_icon(&data, atlas, 3, 4).unwrap();
        assert_eq!(cropped.len(), 3 * 4 * 4);
        assert!(cropped.as_chunks::<4>().0.iter().all(|pixel| *pixel == [255, 0, 0, 255]));
    }

    #[test]
    fn bc7_atlas_decodes_unaligned_edge_blocks_and_rejects_truncation() {
        let block = vnab_model::bcn::bc7(&[[255, 0, 0, 255]; 16]);
        let data = block.repeat(4);
        let atlas = Atlas { width: 8, height: 8, left: 3, top: 2, format: AtlasFormat::Bc7 };
        let cropped = decode_bc7_icon(&data, atlas, 3, 4).unwrap();
        assert_eq!(cropped.len(), 3 * 4 * 4);
        assert!(cropped.as_chunks::<4>().0.iter().all(|pixel| pixel[0] > 240 && pixel[1] < 8 && pixel[2] < 8 && pixel[3] > 240));
        assert!(decode_bc7_icon(&data[..data.len() - 1], atlas, 3, 4).is_err());
    }

    #[test]
    fn inspect_reports_timelines_icon_extras_metadata_and_unknown_mask() {
        let mut psb = sample();
        // 给 icon body/a 加一个额外键 `type = "RGBA8"`。
        if let Some(Value::Dict(ic)) = psb.root.pick_mut(&[
            crate::psb::Step::Key("source".into()),
            crate::psb::Step::Key("body".into()),
            crate::psb::Step::Key("icon".into()),
            crate::psb::Step::Key("a".into()),
        ]) {
            ic.push(("type".into(), Value::str("RGBA8")));
        }
        // 给 metadata 加 mouthControl，并在已有 timelineControl 里追加一条时间线。
        if let Value::Dict(root) = &mut psb.root
            && let Some((_, Value::Dict(md))) = root.iter_mut().find(|(k, _)| k == "metadata")
        {
            md.push(("mouthControl".into(), Value::str("voice_sync")));
            if let Some((_, Value::List(tls))) = md.iter_mut().find(|(k, _)| k == "timelineControl") {
                tls.push(d(&[("label", Value::str("blink_loop")), ("lastTime", f(120.0))]));
            }
        }
        // 给第一帧的 content.mask 设一个未知位 0x100_0000。
        if let Some(Value::Dict(content)) = psb.root.pick_mut(&[
            crate::psb::Step::Key("object".into()),
            crate::psb::Step::Key("all".into()),
            crate::psb::Step::Key("motion".into()),
            crate::psb::Step::Key("top".into()),
            crate::psb::Step::Key("layer".into()),
            crate::psb::Step::At(0),
            crate::psb::Step::Key("frameList".into()),
            crate::psb::Step::At(0),
            crate::psb::Step::Key("content".into()),
        ]) {
            for (k, v) in content.iter_mut() {
                if k == "mask" {
                    let cur = v.as_f64().unwrap_or(0.0) as i64;
                    *v = Value::int(cur | 0x100_0000);
                }
            }
        }

        let model = Model::open(&psb).unwrap();
        let rep = inspect(&model);
        let md = rep.sections.iter().find(|s| s.id == "metadata").unwrap();
        assert!(md.rows.iter().any(|r| r.key == "mouthControl" && r.value == "voice_sync"));
        let icons = rep.sections.iter().find(|s| s.id == "icon_extras").unwrap();
        assert!(icons.rows.iter().any(|r| r.key == "body/a" && r.value.contains("type=RGBA8")));
        assert!(rep.markers.iter().any(|mk| mk.label == "blink_loop"));
        let unk = rep.sections.iter().find(|s| s.id == "unknown").unwrap();
        assert!(unk.rows.iter().any(|r| r.key == "0x1000000" && r.warn));
        assert!(rep.warnings.iter().any(|w| w.contains("0x1000000")));
    }
}
