//! moc3：Cubism 模型的数据，求值、绘制用的各表。文件逐段的无损读写在 [`super::raw`]（各段的意义、元素、版本见那里）。
//!
//! 读完做一遍一致性检查（[`Moc3::check`]，相当于 Core 的 `csmHasMocConsistency`）：所有下标、范围、父子先后、
//! 枚举值、关键形个数都核对过，求值和绘制时直接用，不再兜底。坏文件、看不懂的版本都报错。

use anyhow::{Context, Result, bail, ensure};

use super::raw::{self, Raw};

pub use super::raw::VERSION;

pub fn is_moc3(b: &[u8]) -> bool {
    b.starts_with(b"MOC3")
}

/// 画布：每单位的像素、原点、大小。
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct CanvasInfo {
    pub pixels_per_unit: f32,
    pub origin: [f32; 2],
    pub size: [f32; 2],
    /// 顶点的 y 向上（否则向下，Core 载入时翻贴图坐标的 v、求值后翻顶点的 y）。
    pub up: bool,
}

/// 一段的起点、长度（数组里的下标）。
#[derive(Debug, Clone, Default)]
pub struct Ranges {
    pub begin: Vec<i32>,
    pub count: Vec<i32>,
}

impl Ranges {
    /// 第 `i` 项的范围（[`Moc3::check`] 核对过：不是负数、不越界）。
    pub fn get(&self, i: usize) -> std::ops::Range<usize> {
        // 空的范围起点可以是 -1（文件里就这么写）。
        if self.count[i] == 0 {
            return 0..0;
        }
        let b = self.begin[i] as usize;
        b..b + self.count[i] as usize
    }

    /// 第 `i` 项的范围在一个长 `len` 的数组里。
    fn check(&self, what: &str, i: usize, len: usize) -> Result<std::ops::Range<usize>> {
        let (b, n) = (self.begin.get(i).copied(), self.count.get(i).copied());
        if n == Some(0) && b.is_some() {
            return Ok(0..0);
        }
        let r = b.zip(n).and_then(|(b, n)| Some(usize::try_from(b).ok()?..usize::try_from(b).ok()?.checked_add(usize::try_from(n).ok()?)?));
        match r {
            Some(r) if r.end <= len => Ok(r),
            _ => bail!("MOC3: {what} {i} 的范围 {b:?}+{n:?} 超出 {len}"),
        }
    }
}

/// 下标 `v` 在 0..len 里（`none`：-1 表示没有）。返回 None = 没有。
fn index(what: &str, i: usize, v: i32, len: usize, none: bool) -> Result<Option<usize>> {
    if none && v == -1 {
        return Ok(None);
    }
    match usize::try_from(v) {
        Ok(x) if x < len => Ok(Some(x)),
        _ => bail!("MOC3: {what} {i} 的下标 {v} 超出 0..{len}"),
    }
}

/// 下标必须有。
fn must(what: &str, i: usize, v: i32, len: usize) -> Result<usize> {
    index(what, i, v, len, false)?.with_context(|| format!("MOC3: {what} {i}"))
}

#[derive(Debug, Clone, Default)]
pub struct Parts {
    pub ids: Vec<String>,
    pub binding: Vec<i32>,
    pub keyforms: Ranges,
    pub visible: Vec<i32>,
    pub enabled: Vec<i32>,
    pub parent: Vec<i32>,
    /// 各关键形：绘制次序。
    pub draw_order: Vec<f32>,
}

#[derive(Debug, Clone, Default)]
pub struct Deformers {
    pub ids: Vec<String>,
    pub binding: Vec<i32>,
    pub visible: Vec<i32>,
    pub enabled: Vec<i32>,
    pub part: Vec<i32>,
    pub parent: Vec<i32>,
    /// 0 弯曲、1 旋转。
    pub kind: Vec<i32>,
    /// 在弯曲、旋转的表里是第几个。
    pub index: Vec<i32>,
}

#[derive(Debug, Clone, Default)]
pub struct Warps {
    pub binding: Vec<i32>,
    pub keyforms: Ranges,
    pub color_begin: Vec<i32>,
    pub points: Vec<i32>,
    pub rows: Vec<i32>,
    pub columns: Vec<i32>,
    /// 格子里按双线性（否则分成两个三角形）。
    pub bilinear: Vec<i32>,
    /// 各关键形：不透明度、网格点的起点。
    pub opacity: Vec<f32>,
    pub position: Vec<i32>,
}

#[derive(Debug, Clone, Default)]
pub struct Rotations {
    pub binding: Vec<i32>,
    pub keyforms: Ranges,
    pub color_begin: Vec<i32>,
    pub base_angle: Vec<f32>,
    /// 各关键形。
    pub opacity: Vec<f32>,
    pub angle: Vec<f32>,
    pub x: Vec<f32>,
    pub y: Vec<f32>,
    pub scale: Vec<f32>,
    pub reflect_x: Vec<i32>,
    pub reflect_y: Vec<i32>,
}

#[derive(Debug, Clone, Default)]
pub struct Meshes {
    pub ids: Vec<String>,
    pub binding: Vec<i32>,
    pub keyforms: Ranges,
    pub color_begin: Vec<i32>,
    pub visible: Vec<i32>,
    pub enabled: Vec<i32>,
    pub part: Vec<i32>,
    pub deformer: Vec<i32>,
    pub texture: Vec<i32>,
    /// 位 0 加算、1 乘算、2 双面、3 遮罩反过来。
    pub flags: Vec<u8>,
    pub points: Vec<i32>,
    pub uv_begin: Vec<i32>,
    pub indices: Ranges,
    pub masks: Ranges,
    /// 各关键形。
    pub opacity: Vec<f32>,
    pub draw_order: Vec<f32>,
    pub position: Vec<i32>,
}

#[derive(Debug, Clone, Default)]
pub struct Parameters {
    pub ids: Vec<String>,
    pub max: Vec<f32>,
    pub min: Vec<f32>,
    pub default: Vec<f32>,
    pub repeat: Vec<i32>,
    pub decimals: Vec<i32>,
    /// 0 普通、1 融合形状。
    pub kind: Vec<i32>,
    pub bindings: Ranges,
    pub blend_bindings: Ranges,
    /// 参数自己的键（第 4 版起）。
    pub keys: Ranges,
}

/// 融合形状（第 4 版起）。
#[derive(Debug, Clone, Default)]
pub struct BlendShapes {
    /// 参数的键、哪个键是基准。
    pub keys: Ranges,
    pub base: Vec<i32>,
    /// 各关键形绑定：参数绑定、关键形的起点、约束。
    pub binding: Vec<i32>,
    pub keyform: Vec<i32>,
    pub keyform_count: Vec<i32>,
    pub constraints: Ranges,
    /// 弯曲、网格：对象、它的绑定。
    pub warp: Vec<i32>,
    pub warp_bindings: Ranges,
    pub mesh: Vec<i32>,
    pub mesh_bindings: Ranges,
    pub constraint_indices: Vec<i32>,
    pub constraint_parameter: Vec<i32>,
    pub constraint_values: Ranges,
    pub constraint_keys: Vec<f32>,
    pub constraint_weights: Vec<f32>,
}

/// 绘制次序的组。
#[derive(Debug, Clone, Default)]
pub struct Orders {
    pub objects: Ranges,
    /// 连子组在内的对象数、次序的最大值、最小值。
    pub total: Vec<i32>,
    pub max: Vec<i32>,
    pub min: Vec<i32>,
    /// 各对象：0 网格、1 部件；编号；部件自己的组。
    pub kind: Vec<i32>,
    pub index: Vec<i32>,
    pub group: Vec<i32>,
}

#[derive(Debug, Clone, Default)]
pub struct Glues {
    pub ids: Vec<String>,
    pub binding: Vec<i32>,
    pub keyforms: Ranges,
    pub a: Vec<i32>,
    pub b: Vec<i32>,
    pub info: Ranges,
    pub weights: Vec<f32>,
    pub points: Vec<u16>,
    pub intensity: Vec<f32>,
}

/// 关键形的颜色（第 4 版起）：乘色、屏幕色。
#[derive(Debug, Clone, Default)]
pub struct Colors {
    pub multiply: [Vec<f32>; 3],
    pub screen: [Vec<f32>; 3],
}

#[derive(Debug, Clone, Default)]
pub struct Moc3 {
    pub version: u8,
    pub canvas: CanvasInfo,
    pub parts: Parts,
    pub deformers: Deformers,
    pub warps: Warps,
    pub rotations: Rotations,
    pub meshes: Meshes,
    pub parameters: Parameters,
    pub blend: BlendShapes,
    pub orders: Orders,
    pub glues: Glues,
    pub colors: Colors,
    pub positions: Vec<f32>,
    /// 参数绑定：键。
    pub keys: Ranges,
    pub key_values: Vec<f32>,
    /// 关键形绑定：用到的参数绑定。
    pub binding_indices: Vec<i32>,
    pub bindings: Ranges,
    pub uvs: Vec<f32>,
    pub indices: Vec<u16>,
    pub masks: Vec<i32>,
}

impl Moc3 {
    /// 读文件（无损读法见 [`raw`]），再做一致性检查。
    pub fn parse(b: &[u8]) -> Result<Self> {
        Self::from_raw_owned(Raw::parse(b)?)
    }

    /// 快速读文件（跳过 [`Raw::write`] 逐字节往返校验，仍做完整 [`Self::check`] 一致性检查），供只读预览与分析使用。
    pub fn parse_fast(b: &[u8]) -> Result<Self> {
        Self::from_raw_owned(Raw::parse_fast(b)?)
    }

    /// 从拥有所有权的 [`Raw`] 零拷贝移出各列并做一致性检查（避免把数 MB 顶点/UV/名称再克隆一份）。
    pub fn from_raw_owned(mut r: Raw) -> Result<Self> {
        let counts = r.counts()?;
        let version = r.version;
        let c = r.canvas;
        let warps = counts[2];
        let params = counts[5];
        let take_col = |cols: &mut [Option<raw::Column>], n: usize| -> Result<raw::Column> {
            cols.get_mut(n).and_then(Option::take).with_context(|| format!("MOC3: section {n} is not in version {version}"))
        };
        let take_ints = |cols: &mut [Option<raw::Column>], n: usize| -> Result<Vec<i32>> {
            match take_col(cols, n)? {
                raw::Column::Int(v) => Ok(v),
                _ => bail!("MOC3: section {n} is not integers"),
            }
        };
        let take_floats = |cols: &mut [Option<raw::Column>], n: usize| -> Result<Vec<f32>> {
            match take_col(cols, n)? {
                raw::Column::Float(v) => Ok(v),
                _ => bail!("MOC3: section {n} is not floats"),
            }
        };
        let take_ints_or_empty =
            |cols: &mut [Option<raw::Column>], n: usize| -> Result<Vec<i32>> { if raw::present(version, n) { take_ints(cols, n) } else { Ok(Vec::new()) } };
        let take_floats_or_empty =
            |cols: &mut [Option<raw::Column>], n: usize| -> Result<Vec<f32>> { if raw::present(version, n) { take_floats(cols, n) } else { Ok(Vec::new()) } };
        let take_shorts = |cols: &mut [Option<raw::Column>], n: usize| -> Result<Vec<u16>> {
            match take_col(cols, n)? {
                raw::Column::Short(v) => Ok(v),
                _ => bail!("MOC3: section {n} is not 16-bit integers"),
            }
        };
        let take_bytes = |cols: &mut [Option<raw::Column>], n: usize| -> Result<Vec<u8>> {
            match take_col(cols, n)? {
                raw::Column::Byte(v) => Ok(v),
                _ => bail!("MOC3: section {n} is not bytes"),
            }
        };
        let take_ids = |cols: &mut [Option<raw::Column>], n: usize| -> Result<Vec<String>> {
            match take_col(cols, n)? {
                raw::Column::Ids(v) => Ok(v),
                _ => bail!("MOC3: section {n} is not names"),
            }
        };
        let take_ranges =
            |cols: &mut [Option<raw::Column>], b: usize| -> Result<Ranges> { Ok(Ranges { begin: take_ints(cols, b)?, count: take_ints(cols, b + 1)? }) };
        let take_ranges_or_empty = |cols: &mut [Option<raw::Column>], b: usize| -> Result<Ranges> {
            if raw::present(version, b) { take_ranges(cols, b) } else { Ok(Ranges::default()) }
        };
        let cols = &mut r.columns;
        let m = Self {
            version,
            canvas: CanvasInfo { pixels_per_unit: c.pixels_per_unit, origin: c.origin, size: c.size, up: c.flags & 1 != 0 },
            parts: Parts {
                ids: take_ids(cols, 3)?,
                binding: take_ints(cols, 4)?,
                keyforms: take_ranges(cols, 5)?,
                visible: take_ints(cols, 7)?,
                enabled: take_ints(cols, 8)?,
                parent: take_ints(cols, 9)?,
                draw_order: take_floats(cols, 58)?,
            },
            deformers: Deformers {
                ids: take_ids(cols, 11)?,
                binding: take_ints(cols, 12)?,
                visible: take_ints(cols, 13)?,
                enabled: take_ints(cols, 14)?,
                part: take_ints(cols, 15)?,
                parent: take_ints(cols, 16)?,
                kind: take_ints(cols, 17)?,
                index: take_ints(cols, 18)?,
            },
            warps: Warps {
                binding: take_ints(cols, 19)?,
                keyforms: take_ranges(cols, 20)?,
                color_begin: take_ints_or_empty(cols, 105)?,
                points: take_ints(cols, 22)?,
                rows: take_ints(cols, 23)?,
                columns: take_ints(cols, 24)?,
                // 第 2 版以前没有：都是两个三角形。
                bilinear: if raw::present(version, 101) { take_ints(cols, 101)? } else { vec![0; warps] },
                opacity: take_floats(cols, 59)?,
                position: take_ints(cols, 60)?,
            },
            rotations: Rotations {
                binding: take_ints(cols, 25)?,
                keyforms: take_ranges(cols, 26)?,
                color_begin: take_ints_or_empty(cols, 106)?,
                base_angle: take_floats(cols, 28)?,
                opacity: take_floats(cols, 61)?,
                angle: take_floats(cols, 62)?,
                x: take_floats(cols, 63)?,
                y: take_floats(cols, 64)?,
                scale: take_floats(cols, 65)?,
                reflect_x: take_ints(cols, 66)?,
                reflect_y: take_ints(cols, 67)?,
            },
            meshes: Meshes {
                ids: take_ids(cols, 33)?,
                binding: take_ints(cols, 34)?,
                keyforms: take_ranges(cols, 35)?,
                color_begin: take_ints_or_empty(cols, 107)?,
                visible: take_ints(cols, 37)?,
                enabled: take_ints(cols, 38)?,
                part: take_ints(cols, 39)?,
                deformer: take_ints(cols, 40)?,
                texture: take_ints(cols, 41)?,
                flags: take_bytes(cols, 42)?,
                points: take_ints(cols, 43)?,
                uv_begin: take_ints(cols, 44)?,
                indices: take_ranges(cols, 45)?,
                masks: take_ranges(cols, 47)?,
                opacity: take_floats(cols, 68)?,
                draw_order: take_floats(cols, 69)?,
                position: take_ints(cols, 70)?,
            },
            parameters: Parameters {
                ids: take_ids(cols, 50)?,
                max: take_floats(cols, 51)?,
                min: take_floats(cols, 52)?,
                default: take_floats(cols, 53)?,
                repeat: take_ints(cols, 54)?,
                decimals: take_ints(cols, 55)?,
                // 第 4 版以前没有融合形状：都是普通参数。
                kind: if raw::present(version, 114) { take_ints(cols, 114)? } else { vec![0; params] },
                bindings: take_ranges(cols, 56)?,
                blend_bindings: take_ranges_or_empty(cols, 115)?,
                keys: take_ranges_or_empty(cols, 103)?,
            },
            positions: take_floats(cols, 71)?,
            binding_indices: take_ints(cols, 72)?,
            bindings: take_ranges(cols, 73)?,
            keys: take_ranges(cols, 75)?,
            key_values: take_floats(cols, 77)?,
            uvs: take_floats(cols, 78)?,
            indices: take_shorts(cols, 79)?,
            masks: take_ints(cols, 80)?,
            orders: Orders {
                objects: take_ranges(cols, 81)?,
                total: take_ints(cols, 83)?,
                max: take_ints(cols, 84)?,
                min: take_ints(cols, 85)?,
                kind: take_ints(cols, 86)?,
                index: take_ints(cols, 87)?,
                group: take_ints(cols, 88)?,
            },
            glues: Glues {
                ids: take_ids(cols, 90)?,
                binding: take_ints(cols, 91)?,
                keyforms: take_ranges(cols, 92)?,
                a: take_ints(cols, 94)?,
                b: take_ints(cols, 95)?,
                info: take_ranges(cols, 96)?,
                weights: take_floats(cols, 98)?,
                points: take_shorts(cols, 99)?,
                intensity: take_floats(cols, 100)?,
            },
            colors: Colors {
                multiply: [take_floats_or_empty(cols, 108)?, take_floats_or_empty(cols, 109)?, take_floats_or_empty(cols, 110)?],
                screen: [take_floats_or_empty(cols, 111)?, take_floats_or_empty(cols, 112)?, take_floats_or_empty(cols, 113)?],
            },
            blend: BlendShapes {
                keys: take_ranges_or_empty(cols, 117)?,
                base: take_ints_or_empty(cols, 119)?,
                binding: take_ints_or_empty(cols, 120)?,
                keyform: take_ints_or_empty(cols, 121)?,
                keyform_count: take_ints_or_empty(cols, 122)?,
                constraints: take_ranges_or_empty(cols, 123)?,
                warp: take_ints_or_empty(cols, 125)?,
                warp_bindings: take_ranges_or_empty(cols, 126)?,
                mesh: take_ints_or_empty(cols, 128)?,
                mesh_bindings: take_ranges_or_empty(cols, 129)?,
                constraint_indices: take_ints_or_empty(cols, 131)?,
                constraint_parameter: take_ints_or_empty(cols, 132)?,
                constraint_values: take_ranges_or_empty(cols, 133)?,
                constraint_keys: take_floats_or_empty(cols, 135)?,
                constraint_weights: take_floats_or_empty(cols, 136)?,
            },
        };
        m.check()?;
        Ok(m)
    }

    /// 从逐段的内容取出求值要用的各表，再做一致性检查。
    pub fn from_raw(r: &Raw) -> Result<Self> {
        Self::from_raw_owned(r.clone())
    }
    /// 一致性检查（相当于 Core 的 `csmHasMocConsistency`）：下标、范围、父子先后、枚举值、关键形个数。
    /// [`Self::parse`] 读完就做；之后求值、绘制直接按下标取。
    pub fn check(&self) -> Result<()> {
        let n_parts = self.parts.ids.len();
        let n_def = self.deformers.ids.len();
        let (n_warp, n_rot) = (self.warps.binding.len(), self.rotations.binding.len());
        let n_mesh = self.meshes.ids.len();
        let n_param = self.parameters.ids.len();
        let n_pb = self.keys.begin.len();
        // 开关只能是 0、1；网格标志只有 4 位认得。
        let switches: [(&str, &[i32]); 10] = [
            ("part visible", &self.parts.visible),
            ("part enabled", &self.parts.enabled),
            ("deformer visible", &self.deformers.visible),
            ("deformer enabled", &self.deformers.enabled),
            ("art mesh visible", &self.meshes.visible),
            ("art mesh enabled", &self.meshes.enabled),
            ("parameter repeat", &self.parameters.repeat),
            ("warp quad source", &self.warps.bilinear),
            ("rotation reflect x", &self.rotations.reflect_x),
            ("rotation reflect y", &self.rotations.reflect_y),
        ];
        for (what, list) in switches {
            if let Some((i, v)) = list.iter().enumerate().find(|(_, v)| !matches!(v, 0 | 1)) {
                bail!("MOC3: {what} {i} is {v} (only 0 and 1 are understood)");
            }
        }
        if let Some((i, f)) = self.meshes.flags.iter().enumerate().find(|(_, f)| *f & !raw::MESH_FLAGS != 0) {
            bail!("MOC3: art mesh {i} flags 0x{f:02X} are not understood");
        }
        for i in 0..self.parameters.keys.begin.len() {
            self.parameters.keys.check("parameter keys", i, self.key_values.len())?;
        }
        // 参数绑定：键（不能没有）。
        for i in 0..n_pb {
            ensure!(!self.keys.check("parameter binding", i, self.key_values.len())?.is_empty(), "MOC3: parameter binding {i} has no keys");
        }
        // 关键形绑定：用到的参数绑定；关键形个数 = 各参数绑定键数的乘积。
        let mut keyforms = Vec::with_capacity(self.bindings.begin.len());
        for b in 0..self.bindings.begin.len() {
            let mut count = 1usize;
            for k in self.bindings.check("keyform binding", b, self.binding_indices.len())? {
                let p = must("keyform binding index", k, self.binding_indices[k], n_pb)?;
                count = count.checked_mul(self.keys.get(p).len()).context("MOC3: keyform count overflows")?;
            }
            keyforms.push(count);
        }
        let object = |what: &str, i: usize, binding: &[i32], kf: &Ranges, len: usize| -> Result<std::ops::Range<usize>> {
            let b = must(what, i, binding[i], keyforms.len())?;
            let r = kf.check(what, i, len)?;
            ensure!(r.len() == keyforms[b], "MOC3: {what} {i} has {} keyforms, its binding {b} needs {}", r.len(), keyforms[b]);
            Ok(r)
        };
        let colors = |what: &str, i: usize, begin: &[i32], kf: std::ops::Range<usize>| -> Result<()> {
            // 第 4 版以前没有关键形颜色。
            let Some(&b) = begin.get(i) else { return Ok(()) };
            let b = usize::try_from(b).ok().with_context(|| format!("MOC3: {what} {i} color {b}"))?;
            let need = b + kf.len();
            let c = &self.colors;
            ensure!(c.multiply.iter().chain(&c.screen).all(|v| need <= v.len()), "MOC3: {what} {i} colors {b}+{} out of range", kf.len());
            Ok(())
        };
        // 关键形的顶点：起点 + 点数 × 2 在顶点数组里。
        let points = |what: &str, i: usize, position: &[i32], k: usize, n: usize| -> Result<()> {
            let at = position.get(k).with_context(|| format!("MOC3: {what} {i} keyform {k} out of range"))?;
            let at = usize::try_from(*at).ok().with_context(|| format!("MOC3: {what} {i} position {at}"))?;
            ensure!(at + n * 2 <= self.positions.len(), "MOC3: {what} {i} points {at}+{n} out of range");
            Ok(())
        };
        let p = &self.parts;
        for i in 0..n_parts {
            object("part", i, &p.binding, &p.keyforms, p.draw_order.len())?;
            // 父部件先求值。
            index("part parent", i, p.parent[i], i, true)?;
        }
        let d = &self.deformers;
        for i in 0..n_def {
            must("deformer binding", i, d.binding[i], keyforms.len())?;
            index("deformer part", i, d.part[i], n_parts, true)?;
            // 父变形器排在前面（Core 按这个次序从上往下变形）。
            index("deformer parent", i, d.parent[i], i, true)?;
            match d.kind[i] {
                0 => must("deformer warp", i, d.index[i], n_warp)?,
                1 => must("deformer rotation", i, d.index[i], n_rot)?,
                k => bail!("MOC3: deformer {i} kind {k}"),
            };
        }
        let w = &self.warps;
        for i in 0..n_warp {
            let r = object("warp", i, &w.binding, &w.keyforms, w.opacity.len())?;
            let (rows, cols) = (w.rows[i], w.columns[i]);
            ensure!(rows >= 1 && cols >= 1, "MOC3: warp {i} grid {rows}×{cols}");
            let n = (rows as usize + 1) * (cols as usize + 1);
            ensure!(w.points[i] == i32::try_from(n)?, "MOC3: warp {i} has {} points, its {rows}×{cols} grid needs {n}", w.points[i]);
            for k in r.clone() {
                points("warp", i, &w.position, k, n)?;
            }
            colors("warp", i, &w.color_begin, r)?;
        }
        let ro = &self.rotations;
        for i in 0..n_rot {
            let r = object("rotation", i, &ro.binding, &ro.keyforms, ro.opacity.len())?;
            colors("rotation", i, &ro.color_begin, r)?;
        }
        let m = &self.meshes;
        let mesh_points = |i: usize| m.points[i] as usize;
        for i in 0..n_mesh {
            let r = object("art mesh", i, &m.binding, &m.keyforms, m.opacity.len())?;
            index("art mesh part", i, m.part[i], n_parts, true)?;
            index("art mesh deformer", i, m.deformer[i], n_def, true)?;
            ensure!(m.texture[i] >= 0 && m.points[i] >= 0, "MOC3: art mesh {i} texture {} points {}", m.texture[i], m.points[i]);
            ensure!(m.flags[i] & 3 != 3, "MOC3: art mesh {i} blend mode 3");
            let n = mesh_points(i);
            let uv = usize::try_from(m.uv_begin[i]).ok().with_context(|| format!("MOC3: art mesh {i} uv {}", m.uv_begin[i]))?;
            ensure!(uv + n * 2 <= self.uvs.len(), "MOC3: art mesh {i} uvs {uv}+{n} out of range");
            let tri = m.indices.check("art mesh indices", i, self.indices.len())?;
            ensure!(tri.len() % 3 == 0, "MOC3: art mesh {i} has {} indices (not triangles)", tri.len());
            if let Some(v) = self.indices[tri].iter().find(|v| usize::from(**v) >= n) {
                bail!("MOC3: art mesh {i} index {v} ≥ {n} points");
            }
            for k in m.masks.check("art mesh masks", i, self.masks.len())? {
                // -1：这一项没有网格（样本里有），不当遮罩。
                index("mask", k, self.masks[k], n_mesh, true)?;
            }
            for k in r.clone() {
                points("art mesh", i, &m.position, k, n)?;
            }
            colors("art mesh", i, &m.color_begin, r)?;
        }
        let pa = &self.parameters;
        let n_blend_keys = self.blend.keys.begin.len();
        for i in 0..n_param {
            ensure!(pa.min[i] <= pa.max[i], "MOC3: parameter {i} min {} > max {}", pa.min[i], pa.max[i]);
            ensure!((0..=15).contains(&pa.decimals[i]), "MOC3: parameter {i} decimal_places {} is out of 0..=15", pa.decimals[i]);
            pa.bindings.check("parameter", i, n_pb)?;
            match pa.kind[i] {
                0 => {}
                1 => {
                    pa.blend_bindings.check("blend parameter", i, n_blend_keys)?;
                }
                k => bail!("MOC3: parameter {i} kind {k}"),
            }
        }
        let bl = &self.blend;
        for i in 0..n_blend_keys {
            let n = bl.keys.check("blend shape binding", i, self.key_values.len())?.len();
            ensure!(n > 0, "MOC3: blend shape binding {i} has no keys");
            must("blend shape base", i, bl.base[i], n)?;
        }
        for i in 0..bl.binding.len() {
            must("blend shape keyform binding", i, bl.binding[i], n_blend_keys)?;
            for c in bl.constraints.check("blend shape constraints", i, bl.constraint_indices.len())? {
                must("blend shape constraint", c, bl.constraint_indices[c], bl.constraint_parameter.len())?;
            }
        }
        for i in 0..bl.constraint_parameter.len() {
            must("blend shape constraint parameter", i, bl.constraint_parameter[i], n_param)?;
            bl.constraint_values.check("blend shape constraint", i, bl.constraint_keys.len().min(bl.constraint_weights.len()))?;
        }
        // 融合形状的关键形：目标的顶点个数。
        let targets = |what: &str, list: &[i32], bindings: &Ranges, count: usize, position: &[i32], n: &dyn Fn(usize) -> usize| -> Result<()> {
            for (i, t) in list.iter().enumerate() {
                let t = must(what, i, *t, count)?;
                for b in bindings.check(what, i, bl.binding.len())? {
                    let keys = self.keys_of_blend(bl.binding[b] as usize);
                    let begin = usize::try_from(bl.keyform[b]).ok().with_context(|| format!("MOC3: {what} keyform {}", bl.keyform[b]))?;
                    for k in begin..begin + keys {
                        points(what, i, position, k, n(t))?;
                    }
                }
            }
            Ok(())
        };
        targets("blend shape warp", &bl.warp, &bl.warp_bindings, n_warp, &w.position, &|t| w.points[t] as usize)?;
        targets("blend shape art mesh", &bl.mesh, &bl.mesh_bindings, n_mesh, &m.position, &mesh_points)?;
        let o = &self.orders;
        let n_groups = o.objects.begin.len();
        for g in 0..n_groups {
            o.objects.check("draw order group", g, o.kind.len())?;
        }
        for i in 0..o.kind.len() {
            match o.kind[i] {
                0 => drop(must("draw order art mesh", i, o.index[i], n_mesh)?),
                1 => {
                    must("draw order part", i, o.index[i], n_parts)?;
                    index("draw order group", i, o.group[i], n_groups, true)?;
                }
                k => bail!("MOC3: draw order object {i} kind {k}"),
            }
        }
        let g = &self.glues;
        for i in 0..g.a.len() {
            object("glue", i, &g.binding, &g.keyforms, g.intensity.len())?;
            let (a, b) = (must("glue mesh", i, g.a[i], n_mesh)?, must("glue mesh", i, g.b[i], n_mesh)?);
            let r = g.info.check("glue", i, g.weights.len().min(g.points.len()))?;
            ensure!(r.len() % 2 == 0, "MOC3: glue {i} has an odd number of points");
            for pair in g.points[r].as_chunks::<2>().0 {
                ensure!(usize::from(pair[0]) < mesh_points(a) && usize::from(pair[1]) < mesh_points(b), "MOC3: glue {i} point {pair:?} out of range");
            }
        }
        Ok(())
    }

    /// 融合形状绑定 `b` 的键数（检查过 `b` 在范围里）。
    fn keys_of_blend(&self, b: usize) -> usize {
        self.blend.keys.get(b).len()
    }

    /// 给人看的概要。
    pub fn summary(&self) -> Vec<(String, String)> {
        let c = &self.canvas;
        let row = |k: &str, v: String| (k.to_owned(), v);
        vec![
            row("version", self.version.to_string()),
            row("canvas", format!("{} × {} (origin {}, {}; {} px/unit)", c.size[0], c.size[1], c.origin[0], c.origin[1], c.pixels_per_unit)),
            row("parts", self.parts.ids.len().to_string()),
            row("deformers", format!("{} (warp {}, rotation {})", self.deformers.ids.len(), self.warps.rows.len(), self.rotations.base_angle.len())),
            row("art meshes", self.meshes.ids.len().to_string()),
            row("parameters", self.parameters.ids.len().to_string()),
            row("glues", self.glues.a.len().to_string()),
        ]
    }

    /// 生成 moc3 的结构化检视报告（版本、画布、各表计数、变形器与网格可见/启用摘要）。
    #[must_use]
    pub fn inspect_report(&self) -> vnab_core::inspect::InspectReport {
        use vnab_core::inspect::{InspectReport, MetaSection};
        use vnab_core::{tr, trf};

        let mut rep = InspectReport::default();
        let c = &self.canvas;
        let mut sec = MetaSection::new("moc3", "MOC3");
        sec.push(tr!("版本", "Version"), format!("v{}", self.version));
        sec.push_detail(
            tr!("画布", "Canvas"),
            format!("{} × {}", c.size[0], c.size[1]),
            format!("origin ({}, {}), {} px/unit, y-axis {}", c.origin[0], c.origin[1], c.pixels_per_unit, if c.up { "up" } else { "down" }),
        );
        let parts_vis = self.parts.visible.iter().filter(|&&v| v != 0).count();
        let parts_en = self.parts.enabled.iter().filter(|&&v| v != 0).count();
        sec.push_detail(
            tr!("部件", "Parts"),
            self.parts.ids.len().to_string(),
            trf!("可见 {parts_vis} / 启用 {parts_en}", "visible {parts_vis} / enabled {parts_en}"),
        );

        let def_total = self.deformers.ids.len();
        let def_vis = self.deformers.visible.iter().filter(|&&v| v != 0).count();
        let def_hidden = def_total.saturating_sub(def_vis);
        let def_en = self.deformers.enabled.iter().filter(|&&v| v != 0).count();
        let mut def_detail = trf!(
            "弯曲 {}，旋转 {}；可见 {def_vis}，隐藏 {def_hidden}，启用 {def_en}",
            "warp {}, rotation {}; visible {def_vis}, hidden {def_hidden}, enabled {def_en}",
            self.warps.rows.len(),
            self.rotations.base_angle.len()
        );
        if def_hidden > 0 {
            let hidden_names: Vec<&str> =
                self.deformers.ids.iter().zip(&self.deformers.visible).filter(|(_, v)| **v == 0).take(8).map(|(id, _)| id.as_str()).collect();
            if !hidden_names.is_empty() {
                def_detail.push_str(&format!(" [{}]", hidden_names.join(", ")));
            }
        }
        sec.push_detail(tr!("变形器", "Deformers"), def_total.to_string(), def_detail);

        let mesh_total = self.meshes.ids.len();
        let mesh_vis = self.meshes.visible.iter().filter(|&&v| v != 0).count();
        let mesh_hidden = mesh_total.saturating_sub(mesh_vis);
        let mesh_en = self.meshes.enabled.iter().filter(|&&v| v != 0).count();
        let mesh_add = self.meshes.flags.iter().filter(|&&f| f & 1 != 0).count();
        let mesh_mul = self.meshes.flags.iter().filter(|&&f| f & 2 != 0).count();
        let mesh_dbl = self.meshes.flags.iter().filter(|&&f| f & 4 != 0).count();
        let mesh_inv = self.meshes.flags.iter().filter(|&&f| f & 8 != 0).count();
        let mesh_masked = self.meshes.masks.count.iter().filter(|&&n| n > 0).count();
        let mut mesh_detail = trf!(
            "可见 {mesh_vis}，隐藏 {mesh_hidden}，启用 {mesh_en}；加算 {mesh_add}，乘算 {mesh_mul}，双面 {mesh_dbl}，遮罩 {mesh_masked}（反遮罩 {mesh_inv}）",
            "visible {mesh_vis}, hidden {mesh_hidden}, enabled {mesh_en}; add {mesh_add}, mul {mesh_mul}, double-sided {mesh_dbl}, masked {mesh_masked} (inverted {mesh_inv})"
        );
        if mesh_hidden > 0 {
            let hidden_names: Vec<&str> =
                self.meshes.ids.iter().zip(&self.meshes.visible).filter(|(_, v)| **v == 0).take(8).map(|(id, _)| id.as_str()).collect();
            if !hidden_names.is_empty() {
                mesh_detail.push_str(&format!(" [{}]", hidden_names.join(", ")));
            }
        }
        sec.push_detail(tr!("网格", "ArtMeshes"), mesh_total.to_string(), mesh_detail);

        let blend_params = self.parameters.kind.iter().filter(|&&k| k == 1).count();
        let regular_params = self.parameters.ids.len().saturating_sub(blend_params);
        let repeat_params = self.parameters.repeat.iter().filter(|&&r| r != 0).count();
        sec.push_detail(
            tr!("参数", "Parameters"),
            self.parameters.ids.len().to_string(),
            trf!(
                "普通 {regular_params}，融合形状 {blend_params}，循环 {repeat_params}",
                "regular {regular_params}, blendshape {blend_params}, repeat {repeat_params}"
            ),
        );
        sec.push(tr!("胶合", "Glues"), self.glues.a.len().to_string());
        sec.push(tr!("绘制次序组", "DrawOrderGroups"), self.orders.objects.begin.len().to_string());
        rep.push_section(sec);
        rep
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;

    /// 造一个 moc3：一个参数（-1…1）、一个部件、一个弯曲变形、一个旋转变形、一张方形网格。
    /// 网格的两个关键形是 x 平移 ±0.25（单位），在弯曲变形里用 0–1 的坐标。
    pub fn sample() -> Vec<u8> {
        let f = |v: &[f32]| v.iter().flat_map(|x| x.to_le_bytes()).collect::<Vec<u8>>();
        let i = |v: &[i32]| v.iter().flat_map(|x| x.to_le_bytes()).collect::<Vec<u8>>();
        let s = |v: &[u16]| v.iter().flat_map(|x| x.to_le_bytes()).collect::<Vec<u8>>();
        let id = |n: &str| [n.as_bytes(), &vec![0; 64 - n.len()]].concat();
        let mut sec: Vec<Vec<u8>> = vec![Vec::new(); 160];
        let mut counts = [0i32; 32];
        counts[..20].copy_from_slice(&[1, 1, 1, 0, 1, 1, 1, 1, 0, 2, 24, 1, 2, 1, 2, 8, 6, 0, 1, 1]);
        sec[0] = i(&counts);
        sec[1] = [f(&[10.0, 5.0, 5.0, 10.0, 10.0]), vec![0; 44]].concat();
        // 部件：绑定 0（没有参数）。
        sec[3] = id("Part");
        (sec[4], sec[5], sec[6], sec[7], sec[8], sec[9]) = (i(&[0]), i(&[0]), i(&[1]), i(&[1]), i(&[1]), i(&[-1]));
        // 弯曲变形：2×2 个点，把 0–1 映到 ±0.5。
        sec[11] = id("Warp");
        (sec[12], sec[14], sec[15], sec[16], sec[17], sec[18]) = (i(&[0]), i(&[1]), i(&[0]), i(&[-1]), i(&[0]), i(&[0]));
        (sec[19], sec[20], sec[21], sec[22], sec[23], sec[24]) = (i(&[0]), i(&[0]), i(&[1]), i(&[4]), i(&[1]), i(&[1]));
        // 网格：绑定 1（参数 0）。
        sec[33] = id("Mesh");
        (sec[34], sec[35], sec[36]) = (i(&[1]), i(&[0]), i(&[2]));
        (sec[38], sec[39], sec[40], sec[41], sec[42]) = (i(&[1]), i(&[0]), i(&[0]), i(&[0]), vec![4]);
        (sec[43], sec[44], sec[45], sec[46], sec[47], sec[48]) = (i(&[4]), i(&[0]), i(&[0]), i(&[6]), i(&[0]), i(&[0]));
        sec[50] = id("Param");
        (sec[51], sec[52], sec[53], sec[54], sec[55], sec[56], sec[57]) = (f(&[1.0]), f(&[-1.0]), f(&[0.0]), i(&[0]), i(&[3]), i(&[0]), i(&[1]));
        (sec[58], sec[59], sec[60]) = (f(&[500.0]), f(&[0.5]), i(&[0]));
        (sec[68], sec[69], sec[70]) = (f(&[1.0, 1.0]), f(&[500.0, 500.0]), i(&[8, 16]));
        let quad = |dx: f32| [0.25 + dx, 0.25, 0.75 + dx, 0.25, 0.25 + dx, 0.75, 0.75 + dx, 0.75];
        sec[71] = f(&[&[-0.5, -0.5, 0.5, -0.5, -0.5, 0.5, 0.5, 0.5][..], &quad(-0.25), &quad(0.25)].concat());
        (sec[72], sec[73], sec[74]) = (i(&[0]), i(&[0, 0]), i(&[0, 1]));
        (sec[75], sec[76], sec[77]) = (i(&[0]), i(&[2]), f(&[-1.0, 1.0]));
        sec[78] = f(&[0.0, 1.0, 1.0, 1.0, 0.0, 0.0, 1.0, 0.0]);
        sec[79] = s(&[0, 1, 2, 1, 3, 2]);
        (sec[81], sec[82], sec[83], sec[84], sec[85]) = (i(&[0]), i(&[1]), i(&[1]), i(&[1000]), i(&[0]));
        (sec[86], sec[87], sec[88]) = (i(&[0]), i(&[0]), i(&[-1]));
        // 变形器、网格显示。
        (sec[13], sec[37]) = (i(&[1]), i(&[1]));
        raw_of(1, &sec, &counts).write().unwrap()
    }

    /// 各段的字节（小端）→ 逐段的内容；没写的段按个数补 0。
    pub fn raw_of(version: u8, sec: &[Vec<u8>], counts: &[i32; 32]) -> Raw {
        let fl = |b: &[u8], k: usize| f32::from_le_bytes(b[k * 4..k * 4 + 4].try_into().unwrap());
        let canvas =
            raw::Canvas { pixels_per_unit: fl(&sec[1], 0), origin: [fl(&sec[1], 1), fl(&sec[1], 2)], size: [fl(&sec[1], 3), fl(&sec[1], 4)], flags: 0 };
        let mut columns = vec![None; raw::TABLE];
        for (n, col) in columns.iter_mut().enumerate() {
            let Some(s) = raw::slot(n).filter(|s| s.since <= version) else { continue };
            let k = counts[s.group] as usize;
            let b = if sec[n].is_empty() { vec![0; k * s.elem.size()] } else { sec[n].clone() };
            let w = |c: &[u8]| u32::from_le_bytes(c.try_into().unwrap());
            *col = Some(match s.elem {
                raw::Elem::F32 => raw::Column::Float(b.chunks(4).map(|c| f32::from_bits(w(c))).collect()),
                raw::Elem::Flags => raw::Column::Byte(b),
                raw::Elem::U16 => raw::Column::Short(b.chunks(2).map(|c| u16::from_le_bytes(c.try_into().unwrap())).collect()),
                raw::Elem::Id => raw::Column::Ids(b.chunks(64).map(|c| String::from_utf8(c.split(|x| *x == 0).next().unwrap().to_vec()).unwrap()).collect()),
                raw::Elem::Runtime => raw::Column::Runtime(k),
                _ => raw::Column::Int(b.chunks(4).map(|c| w(c).cast_signed()).collect()),
            });
        }
        Raw { version, big_endian: false, canvas, columns }
    }

    #[test]
    fn parse_and_damage() {
        let b = sample();
        let m = Moc3::parse(&b).unwrap();
        let mf = Moc3::parse_fast(&b).unwrap();
        assert_eq!((m.parts.ids[0].as_str(), m.meshes.ids[0].as_str(), m.parameters.ids[0].as_str()), ("Part", "Mesh", "Param"));
        assert_eq!(
            (&mf.parts.ids, &mf.meshes.ids, &mf.parameters.ids, &mf.positions, &mf.uvs, &mf.indices),
            (&m.parts.ids, &m.meshes.ids, &m.parameters.ids, &m.positions, &m.uvs, &m.indices)
        );
        assert_eq!((m.canvas.pixels_per_unit, m.keys.get(0), m.positions.len()), (10.0, 0..2, 24));
        for n in 0..b.len() {
            drop(Moc3::parse(&b[..n]));
        }
        assert!(Moc3::parse(b"MOC3").is_err());
        // 看不懂的版本、字节序标记。
        for (at, v) in [(4, 5u8), (4, 0), (5, 2)] {
            let mut x = b.clone();
            x[at] = v;
            assert!(Moc3::parse(&x).is_err(), "{at} {v}");
        }
        // 一致性检查：下标越界、父变形器排在后面、关键形个数对不上、混合方式 3。
        let mut m = Moc3::parse(&b).unwrap();
        m.meshes.texture[0] = -1;
        assert!(m.check().is_err());
        let mut m = Moc3::parse(&b).unwrap();
        m.deformers.parent[0] = 0;
        assert!(format!("{:#}", m.check().unwrap_err()).contains("parent"));
        let mut m = Moc3::parse(&b).unwrap();
        m.meshes.keyforms.count[0] = 1;
        assert!(m.check().is_err());
        let mut m = Moc3::parse(&b).unwrap();
        m.meshes.flags[0] |= 3;
        assert!(m.check().is_err());
        let mut m = Moc3::parse(&b).unwrap();
        m.indices[0] = 9;
        assert!(m.check().is_err());
        // decimal_places 超出 0..=15 必须报错。
        let mut m = Moc3::parse(&b).unwrap();
        m.parameters.decimals[0] = -1;
        assert!(m.check().is_err());
        let mut m = Moc3::parse(&b).unwrap();
        m.parameters.decimals[0] = 16;
        assert!(m.check().is_err());
    }
}
