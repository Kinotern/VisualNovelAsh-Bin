//! moc3 的段：逐段原样读写（无损）。
//!
//! 文件：64 字节的头（`MOC3`、版本、字节序标记，其余 0），偏移 64 起 160 项段表（每项 4 字节，按文件字节序），
//! 段表之后到 0x7C0 是 0，各段从 0x7C0 起按段号依次排。每段是“某个个数 × 元素”的数组（个数在第 0 段的计数表里），
//! 段的意义、元素大小、个数在计数表的哪一项、哪一版起有，照 `krkrlive2d.dll` 里 Cubism Core 换字节序
//! （0x1004B0D0）和把段表换成指针（0x10048130）的两段代码，见 [`SLOTS`]。
//!
//! 排法（样本 86 个模型逐字节核对过，读的时候照这个写一遍、和原文件比，不一样就报错）：
//! 每段起点对齐到 64 字节，只有字符串（64 字节一个）的段对齐到 8 字节（紧跟在 8 字节一项的运行区后面）；
//! 段之间、文件末尾补 0 到 64 字节的整数倍；没有元素的段的偏移是对齐后的当前位置；运行区（Core 载入后自己用的指针区，
//! 8 字节一项）全是 0；字符串是 UTF-8，`\0` 结尾，后面全是 0。这一版没有的段，段表里是 0。

use anyhow::{Context, Result, bail, ensure};

/// 认得的最新版本：4（Cubism 4.2）。第 5 版起 `krkrlive2d.dll` 的 Core 就不认（读的时候“版本 > 4”报错），这里也报错。
pub const VERSION: u8 = 4;

/// 各版本对应的 Cubism 版本（文件头的版本号 → 字符串）。
pub fn version_name(v: u8) -> &'static str {
    match v {
        1 => "3.0",
        2 => "3.3",
        3 => "4.0",
        4 => "4.2",
        _ => "?",
    }
}

/// 第一个段的位置：头 64 字节 + 段表（Core 给段表留了 0x780 字节，用到 160 项，其余是 0）。
pub const FIRST: usize = 0x7C0;
/// 段表的项数。
pub const TABLE: usize = 160;

/// 段里一个元素的样子。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Elem {
    I32,
    F32,
    /// 只能是 0、1 的 32 位整数。
    Bool,
    /// 32 位整数，值是这几个字符串的下标。
    Enum(&'static [&'static str]),
    /// 网格的标志（1 字节）。
    Flags,
    U16,
    /// 64 字节的字符串。
    Id,
    /// 运行区：Core 载入后放指针，文件里是 0（8 字节一项）。
    Runtime,
}

impl Elem {
    pub fn size(self) -> usize {
        match self {
            Self::I32 | Self::F32 | Self::Bool | Self::Enum(_) => 4,
            Self::Flags => 1,
            Self::U16 => 2,
            Self::Id => 64,
            Self::Runtime => 8,
        }
    }
}

/// 一段：属于哪一组（个数在计数表的第几项）、字段字、元素、哪一版起有。
#[derive(Debug, Clone, Copy)]
pub struct Slot {
    pub group: usize,
    pub field: &'static str,
    pub elem: Elem,
    pub since: u8,
}

const fn s(group: usize, field: &'static str, elem: Elem) -> Slot {
    Slot { group, field, elem, since: 1 }
}

const fn v(since: u8, group: usize, field: &'static str, elem: Elem) -> Slot {
    Slot { group, field, elem, since }
}

pub const DEFORMER_TYPES: &[&str] = &["warp", "rotation"];
pub const PARAMETER_TYPES: &[&str] = &["normal", "blend_shape"];
pub const OBJECT_TYPES: &[&str] = &["art_mesh", "part"];

use Elem::{Bool, Enum, F32, Flags, I32, Id, Runtime, U16};

/// 第 2 段起的各段（下标 = 段号 - 2）。第 0 段是计数表（32 项），第 1 段是画布（5 个浮点数 + 1 字节标志，共 64 字节）。
pub const SLOTS: [Slot; 135] = [
    // 2–9 部件
    s(0, "runtime", Runtime),
    s(0, "id", Id),
    s(0, "keyform_binding", I32),
    s(0, "keyform_begin", I32),
    s(0, "keyform_count", I32),
    s(0, "visible", Bool),
    s(0, "enabled", Bool),
    s(0, "parent_part", I32),
    // 10–18 变形器
    s(1, "runtime", Runtime),
    s(1, "id", Id),
    s(1, "keyform_binding", I32),
    s(1, "visible", Bool),
    s(1, "enabled", Bool),
    s(1, "parent_part", I32),
    s(1, "parent_deformer", I32),
    s(1, "type", Enum(DEFORMER_TYPES)),
    s(1, "specific_index", I32),
    // 19–24 弯曲变形器
    s(2, "keyform_binding", I32),
    s(2, "keyform_begin", I32),
    s(2, "keyform_count", I32),
    s(2, "vertex_count", I32),
    s(2, "rows", I32),
    s(2, "columns", I32),
    // 25–28 旋转变形器
    s(3, "keyform_binding", I32),
    s(3, "keyform_begin", I32),
    s(3, "keyform_count", I32),
    s(3, "base_angle", F32),
    // 29–48 网格
    s(4, "runtime0", Runtime),
    s(4, "runtime1", Runtime),
    s(4, "runtime2", Runtime),
    s(4, "runtime3", Runtime),
    s(4, "id", Id),
    s(4, "keyform_binding", I32),
    s(4, "keyform_begin", I32),
    s(4, "keyform_count", I32),
    s(4, "visible", Bool),
    s(4, "enabled", Bool),
    s(4, "parent_part", I32),
    s(4, "parent_deformer", I32),
    s(4, "texture", I32),
    s(4, "flags", Flags),
    s(4, "vertex_count", I32),
    s(4, "uv_begin", I32),
    s(4, "position_index_begin", I32),
    s(4, "position_index_count", I32),
    s(4, "mask_begin", I32),
    s(4, "mask_count", I32),
    // 49–57 参数
    s(5, "runtime", Runtime),
    s(5, "id", Id),
    s(5, "max", F32),
    s(5, "min", F32),
    s(5, "default", F32),
    s(5, "repeat", Bool),
    s(5, "decimal_places", I32),
    s(5, "binding_begin", I32),
    s(5, "binding_count", I32),
    // 58 部件的关键形
    s(6, "draw_order", F32),
    // 59–60 弯曲变形器的关键形
    s(7, "opacity", F32),
    s(7, "position_begin", I32),
    // 61–67 旋转变形器的关键形
    s(8, "opacity", F32),
    s(8, "angle", F32),
    s(8, "origin_x", F32),
    s(8, "origin_y", F32),
    s(8, "scale", F32),
    s(8, "reflect_x", Bool),
    s(8, "reflect_y", Bool),
    // 68–70 网格的关键形
    s(9, "opacity", F32),
    s(9, "draw_order", F32),
    s(9, "position_begin", I32),
    // 71 关键形的顶点（x、y 交替）
    s(10, "value", F32),
    // 72 关键形绑定用到的参数绑定
    s(11, "parameter_binding", I32),
    // 73–74 关键形绑定
    s(12, "begin", I32),
    s(12, "count", I32),
    // 75–76 参数绑定
    s(13, "key_begin", I32),
    s(13, "key_count", I32),
    // 77 键
    s(14, "value", F32),
    // 78 贴图坐标（u、v 交替）
    s(15, "value", F32),
    // 79 三角形的顶点下标
    s(16, "value", U16),
    // 80 遮罩（网格下标，-1 是空项）
    s(17, "value", I32),
    // 81–85 绘制次序组
    s(18, "object_begin", I32),
    s(18, "object_count", I32),
    s(18, "object_total_count", I32),
    s(18, "maximum_draw_order", I32),
    s(18, "minimum_draw_order", I32),
    // 86–88 绘制次序组的对象
    s(19, "type", Enum(OBJECT_TYPES)),
    s(19, "index", I32),
    s(19, "self_group", I32),
    // 89–97 胶合
    s(20, "runtime", Runtime),
    s(20, "id", Id),
    s(20, "keyform_binding", I32),
    s(20, "keyform_begin", I32),
    s(20, "keyform_count", I32),
    s(20, "art_mesh_a", I32),
    s(20, "art_mesh_b", I32),
    s(20, "info_begin", I32),
    s(20, "info_count", I32),
    // 98–99 胶合的点对
    s(21, "weight", F32),
    s(21, "position_index", U16),
    // 100 胶合的关键形
    s(22, "intensity", F32),
    // 101 第 2 版（3.3）：弯曲变形器格子里按双线性（否则两个三角形）
    v(2, 2, "quad_source", Bool),
    // 102–136 第 4 版（4.2）
    v(4, 5, "runtime2", Runtime),
    v(4, 5, "key_begin", I32),
    v(4, 5, "key_count", I32),
    v(4, 2, "color_begin", I32),
    v(4, 3, "color_begin", I32),
    v(4, 4, "color_begin", I32),
    v(4, 23, "r", F32),
    v(4, 23, "g", F32),
    v(4, 23, "b", F32),
    v(4, 24, "r", F32),
    v(4, 24, "g", F32),
    v(4, 24, "b", F32),
    v(4, 5, "type", Enum(PARAMETER_TYPES)),
    v(4, 5, "blend_shape_binding_begin", I32),
    v(4, 5, "blend_shape_binding_count", I32),
    v(4, 25, "key_begin", I32),
    v(4, 25, "key_count", I32),
    v(4, 25, "base_key_index", I32),
    v(4, 26, "parameter_binding", I32),
    v(4, 26, "keyform_begin", I32),
    v(4, 26, "keyform_count", I32),
    v(4, 26, "constraint_begin", I32),
    v(4, 26, "constraint_count", I32),
    v(4, 27, "target", I32),
    v(4, 27, "binding_begin", I32),
    v(4, 27, "binding_count", I32),
    v(4, 28, "target", I32),
    v(4, 28, "binding_begin", I32),
    v(4, 28, "binding_count", I32),
    v(4, 29, "constraint", I32),
    v(4, 30, "parameter", I32),
    v(4, 30, "value_begin", I32),
    v(4, 30, "value_count", I32),
    v(4, 31, "key", F32),
    v(4, 31, "weight", F32),
];

/// 计数表各项（= 各组）的字符串。第 23 项起是第 4 版的。
pub const GROUPS: [&str; 32] = [
    "parts",
    "deformers",
    "warp_deformers",
    "rotation_deformers",
    "art_meshes",
    "parameters",
    "part_keyforms",
    "warp_deformer_keyforms",
    "rotation_deformer_keyforms",
    "art_mesh_keyforms",
    "keyform_positions",
    "keyform_binding_indices",
    "keyform_bindings",
    "parameter_bindings",
    "keys",
    "uvs",
    "position_indices",
    "drawable_masks",
    "draw_order_groups",
    "draw_order_group_objects",
    "glues",
    "glue_info",
    "glue_keyforms",
    "keyform_multiply_colors",
    "keyform_screen_colors",
    "blend_shape_parameter_bindings",
    "blend_shape_keyform_bindings",
    "blend_shape_warp_deformers",
    "blend_shape_art_meshes",
    "blend_shape_constraint_indices",
    "blend_shape_constraints",
    "blend_shape_constraint_values",
];

/// 段号 → 段。
pub fn slot(n: usize) -> Option<&'static Slot> {
    n.checked_sub(2).and_then(|i| SLOTS.get(i))
}

/// 一段的内容。
#[derive(Debug, Clone, PartialEq)]
pub enum Column {
    Int(Vec<i32>),
    Float(Vec<f32>),
    Byte(Vec<u8>),
    Short(Vec<u16>),
    Ids(Vec<String>),
    /// 运行区：只记个数（内容是 0）。
    Runtime(usize),
}

impl Column {
    pub fn len(&self) -> usize {
        match self {
            Self::Int(v) => v.len(),
            Self::Float(v) => v.len(),
            Self::Byte(v) => v.len(),
            Self::Short(v) => v.len(),
            Self::Ids(v) => v.len(),
            Self::Runtime(n) => *n,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// 画布：每单位的像素、原点、大小、标志（位 0：顶点的 y 向上）。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Canvas {
    pub pixels_per_unit: f32,
    pub origin: [f32; 2],
    pub size: [f32; 2],
    pub flags: u8,
}

/// 认得的画布标志位。
pub const CANVAS_FLAGS: u8 = 1;
/// 认得的网格标志位：0 加算、1 乘算、2 双面、3 遮罩反过来。
pub const MESH_FLAGS: u8 = 0b1111;

/// 整个文件，逐段。
#[derive(Debug, Clone, PartialEq)]
pub struct Raw {
    pub version: u8,
    pub big_endian: bool,
    pub canvas: Canvas,
    /// 下标是段号；第 0、1 段和这一版没有的段是 None。
    pub columns: Vec<Option<Column>>,
}

/// 这一版有没有这一段。
pub fn present(version: u8, n: usize) -> bool {
    slot(n).is_some_and(|s| s.since <= version)
}

/// 这一版的计数表用到第几项（不含）：第 4 版 32 项，以前 23 项。
pub fn groups_of(version: u8) -> usize {
    if version >= 4 { 32 } else { 23 }
}

fn align(at: usize, to: usize) -> usize {
    at.div_ceil(to) * to
}

/// 段的对齐：字符串 8 字节，别的 64 字节。
fn alignment(e: Elem) -> usize {
    if e == Elem::Id { 8 } else { 64 }
}

impl Raw {
    /// 第 `n` 段（这一版有的）。
    pub fn column(&self, n: usize) -> Result<&Column> {
        self.columns.get(n).and_then(Option::as_ref).with_context(|| format!("MOC3: section {n} is not in version {}", self.version))
    }

    pub fn ints(&self, n: usize) -> Result<&[i32]> {
        match self.column(n)? {
            Column::Int(v) => Ok(v),
            _ => bail!("MOC3: section {n} is not integers"),
        }
    }

    pub fn floats(&self, n: usize) -> Result<&[f32]> {
        match self.column(n)? {
            Column::Float(v) => Ok(v),
            _ => bail!("MOC3: section {n} is not floats"),
        }
    }

    /// 没有这一段（版本低）时给空。
    pub fn ints_or_empty(&self, n: usize) -> Result<&[i32]> {
        if present(self.version, n) { self.ints(n) } else { Ok(&[]) }
    }

    pub fn floats_or_empty(&self, n: usize) -> Result<&[f32]> {
        if present(self.version, n) { self.floats(n) } else { Ok(&[]) }
    }

    pub fn shorts(&self, n: usize) -> Result<&[u16]> {
        match self.column(n)? {
            Column::Short(v) => Ok(v),
            _ => bail!("MOC3: section {n} is not 16-bit integers"),
        }
    }

    pub fn bytes(&self, n: usize) -> Result<&[u8]> {
        match self.column(n)? {
            Column::Byte(v) => Ok(v),
            _ => bail!("MOC3: section {n} is not bytes"),
        }
    }

    pub fn ids(&self, n: usize) -> Result<&[String]> {
        match self.column(n)? {
            Column::Ids(v) => Ok(v),
            _ => bail!("MOC3: section {n} is not names"),
        }
    }

    /// 各组的个数：组里各段一样长，不一样的报错；这一版没有的组是 0。
    pub fn counts(&self) -> Result<[usize; 32]> {
        let mut out = [None; 32];
        for (n, c) in self.columns.iter().enumerate() {
            let (Some(c), Some(s)) = (c, slot(n)) else { continue };
            match out[s.group] {
                None => out[s.group] = Some(c.len()),
                Some(k) => ensure!(k == c.len(), "MOC3: {} has {k} items but its {} has {}", GROUPS[s.group], s.field, c.len()),
            }
        }
        Ok(out.map(|x| x.unwrap_or(0)))
    }

    /// 解析 moc3 并执行逐字节重序列化往返校验（供编辑、导出与测试使用）。
    pub fn parse(b: &[u8]) -> Result<Self> {
        Self::parse_inner(b, true)
    }

    /// 快速解析 moc3（跳过逐字节重序列化往返校验，供只读预览与分析路径使用）。
    pub fn parse_fast(b: &[u8]) -> Result<Self> {
        Self::parse_inner(b, false)
    }

    fn parse_inner(b: &[u8], verify_roundtrip: bool) -> Result<Self> {
        ensure!(b.starts_with(b"MOC3") && b.len() >= FIRST, "not a MOC3 file");
        let version = b[4];
        ensure!((1..=VERSION).contains(&version), "MOC3: version {version} (only 1–{VERSION} are understood)");
        let big_endian = match b[5] {
            0 => false,
            1 => true,
            f => bail!("MOC3: endian flag {f}"),
        };
        let word = |at: usize| -> Result<u32> {
            let w = *b.get(at..).and_then(|x| x.first_chunk::<4>()).context("MOC3: truncated")?;
            Ok(if big_endian { u32::from_be_bytes(w) } else { u32::from_le_bytes(w) })
        };
        let offset = |n: usize| -> Result<usize> { Ok(word(64 + n * 4)? as usize) };
        let counts_at = offset(0)?;
        let mut counts = [0usize; 32];
        for (i, c) in counts.iter_mut().enumerate() {
            let v = word(counts_at + i * 4)?.cast_signed();
            *c = usize::try_from(v).ok().filter(|v| *v <= b.len()).with_context(|| format!("MOC3: count {i} is {v}"))?;
        }
        for (i, c) in counts.iter().enumerate().skip(groups_of(version)) {
            ensure!(*c == 0, "MOC3: count {i} ({}) is {c}, version {version} has no such items", GROUPS[i]);
        }
        let at = offset(1)?;
        let f = |k: usize| -> Result<f32> { Ok(f32::from_bits(word(at + k * 4)?)) };
        let canvas = Canvas { pixels_per_unit: f(0)?, origin: [f(1)?, f(2)?], size: [f(3)?, f(4)?], flags: *b.get(at + 20).context("MOC3: truncated")? };
        ensure!(canvas.flags & !CANVAS_FLAGS == 0, "MOC3: canvas flags 0x{:02X} are not understood", canvas.flags);
        let mut columns = vec![None; TABLE];
        for (n, col) in columns.iter_mut().enumerate().skip(2) {
            let Some(s) = slot(n).filter(|s| s.since <= version) else { continue };
            let at = offset(n)?;
            let count = counts[s.group];
            let byte_len = count.checked_mul(s.elem.size()).with_context(|| format!("MOC3: section {n} ({}.{}) size overflow", GROUPS[s.group], s.field))?;
            let data = b.get(at..).and_then(|x| x.get(..byte_len)).with_context(|| format!("MOC3: section {n} ({}.{}) truncated", GROUPS[s.group], s.field))?;
            let w4 = |c: &[u8; 4]| if big_endian { u32::from_be_bytes(*c) } else { u32::from_le_bytes(*c) };
            *col = Some(match s.elem {
                I32 | Bool | Enum(_) => Column::Int(data.as_chunks::<4>().0.iter().map(|c| w4(c).cast_signed()).collect()),
                F32 => Column::Float(data.as_chunks::<4>().0.iter().map(|c| f32::from_bits(w4(c))).collect()),
                Flags => Column::Byte(data.to_vec()),
                U16 => {
                    Column::Short(data.as_chunks::<2>().0.iter().map(|c| if big_endian { u16::from_be_bytes(*c) } else { u16::from_le_bytes(*c) }).collect())
                }
                Id => Column::Ids(
                    data.chunks(64)
                        .enumerate()
                        .map(|(i, c)| {
                            let name = c.split(|x| *x == 0).next().unwrap_or_default();
                            String::from_utf8(name.to_vec()).map_err(|_| anyhow::anyhow!("MOC3: {} {i}: the name is not UTF-8", GROUPS[s.group]))
                        })
                        .collect::<Result<_>>()?,
                ),
                Runtime => Column::Runtime(count),
            });
        }
        let raw = Self { version, big_endian, canvas, columns };
        if verify_roundtrip {
            // 照 Cubism 的排法写一遍，和原文件逐字节比：段表、对齐、补的 0、运行区、字符串后面的 0 都匹配才算无损解析。
            let again = raw.write()?;
            if again != b {
                let at = again.iter().zip(b).position(|(x, y)| x != y).unwrap_or(again.len().min(b.len()));
                let near = (2..TABLE).filter(|n| present(version, *n)).filter(|n| offset(*n).is_ok_and(|o| o <= at)).max();
                let what = near.and_then(slot).map_or_else(|| "header".to_owned(), |s| format!("{}.{}", GROUPS[s.group], s.field));
                bail!("MOC3: the layout differs from the Cubism layout at byte {at} (near {what}; {} vs {} bytes)", b.len(), again.len());
            }
        }
        Ok(raw)
    }

    /// 照 Cubism 的排法写出来。
    pub fn write(&self) -> Result<Vec<u8>> {
        ensure!((1..=VERSION).contains(&self.version), "MOC3: version {} (only 1–{VERSION} are understood)", self.version);
        ensure!(self.columns.len() == TABLE, "MOC3: {} sections", self.columns.len());
        for (n, c) in self.columns.iter().enumerate() {
            ensure!(c.is_some() == present(self.version, n), "MOC3: section {n} does not belong to version {}", self.version);
        }
        ensure!(self.canvas.flags & !CANVAS_FLAGS == 0, "MOC3: canvas flags 0x{:02X} are not understood", self.canvas.flags);
        let counts = self.counts()?;
        let big = self.big_endian;
        let w32 = |out: &mut Vec<u8>, v: u32| out.extend(if big { v.to_be_bytes() } else { v.to_le_bytes() });
        let mut out = vec![0u8; FIRST];
        out[..4].copy_from_slice(b"MOC3");
        out[4] = self.version;
        out[5] = u8::from(big);
        let mut table = [0u32; TABLE];
        let place = |out: &mut Vec<u8>, to: usize| -> Result<u32> {
            let at = align(out.len(), to);
            out.resize(at, 0);
            u32::try_from(at).context("MOC3: larger than 4 GB")
        };
        table[0] = place(&mut out, 64)?;
        for c in counts {
            w32(&mut out, u32::try_from(c)?);
        }
        table[1] = place(&mut out, 64)?;
        let c = &self.canvas;
        for f in [c.pixels_per_unit, c.origin[0], c.origin[1], c.size[0], c.size[1]] {
            w32(&mut out, f.to_bits());
        }
        out.push(c.flags);
        for (n, (at, col)) in table.iter_mut().zip(&self.columns).enumerate().skip(2) {
            let (Some(s), Some(col)) = (slot(n), col) else { continue };
            *at = place(&mut out, alignment(s.elem))?;
            match (s.elem, col) {
                (I32 | Bool | Enum(_), Column::Int(v)) => v.iter().for_each(|x| w32(&mut out, x.cast_unsigned())),
                (F32, Column::Float(v)) => v.iter().for_each(|x| w32(&mut out, x.to_bits())),
                (Flags, Column::Byte(v)) => out.extend(v),
                (U16, Column::Short(v)) => v.iter().for_each(|x| out.extend(if big { x.to_be_bytes() } else { x.to_le_bytes() })),
                (Id, Column::Ids(v)) => {
                    for (i, id) in v.iter().enumerate() {
                        ensure!(id.len() < 64 && !id.contains('\0'), "MOC3: {} {i}: the name {id:?} is longer than 63 bytes or has a NUL", GROUPS[s.group]);
                        out.extend(id.as_bytes());
                        out.resize(out.len() + 64 - id.len(), 0);
                    }
                }
                (Runtime, Column::Runtime(k)) => out.resize(out.len() + k * 8, 0),
                _ => bail!("MOC3: section {n} ({}.{}) has the wrong kind of values", GROUPS[s.group], s.field),
            }
        }
        place(&mut out, 64)?;
        let mut head = Vec::with_capacity(TABLE * 4);
        for t in table {
            w32(&mut head, t);
        }
        out[64..64 + TABLE * 4].copy_from_slice(&head);
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn table_matches_the_core() {
        // 各版本段数：第 1 版 2–100，第 2、3 版加 101，第 4 版加 102–136。
        let count = |v: u8| (2..TABLE).filter(|n| present(v, *n)).count();
        assert_eq!((count(1), count(2), count(3), count(4)), (99, 100, 100, 135));
        // 每组至少有一段（个数才能从段里得出）。
        for v in 1..=VERSION {
            for g in 0..groups_of(v) {
                assert!((2..TABLE).any(|n| present(v, n) && slot(n).unwrap().group == g), "{v} {g}");
            }
        }
    }

    #[test]
    fn round_trip_and_damage() {
        let b = super::super::moc3::tests::sample();
        let raw = Raw::parse(&b).unwrap();
        assert_eq!(Raw::parse_fast(&b).unwrap(), raw);
        assert_eq!(raw.write().unwrap(), b);
        // 改成大端写出来再读回。
        let mut big = raw.clone();
        big.big_endian = true;
        let bb = big.write().unwrap();
        assert_eq!(Raw::parse(&bb).unwrap(), big);
        assert_eq!(Raw::parse_fast(&bb).unwrap(), big);
        // 补的 0 被改、多一个字节、版本不认识：严格模式报错，快速模式仅跳过末尾填充校验但仍校验版本。
        let mut x = b.clone();
        let last = x.len() - 1;
        x[last] = 1;
        assert!(Raw::parse(&x).is_err());
        assert_eq!(Raw::parse_fast(&x).unwrap(), raw);
        let mut x = b.clone();
        x.push(0);
        assert!(Raw::parse(&x).is_err());
        let mut x = b.clone();
        x[4] = 5;
        assert!(Raw::parse(&x).is_err());
        assert!(Raw::parse_fast(&x).is_err());
        for n in 0..b.len() {
            drop(Raw::parse(&b[..n]));
        }
        // 第 2、4 版也一样往返。
        for v in [2, 3, 4] {
            let mut r = raw.clone();
            r.version = v;
            for n in 2..TABLE {
                if present(v, n) && r.columns[n].is_none() {
                    let s = slot(n).unwrap();
                    let k = r.counts().unwrap()[s.group];
                    r.columns[n] = Some(match s.elem {
                        F32 => Column::Float(vec![0.0; k]),
                        Runtime => Column::Runtime(k),
                        _ => Column::Int(vec![0; k]),
                    });
                }
            }
            let w = r.write().unwrap();
            assert_eq!(Raw::parse(&w).unwrap(), r, "{v}");
        }
    }
}
