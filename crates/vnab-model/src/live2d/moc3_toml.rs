//! moc3 ⇄ TOML：逐段的内容（[`Raw`]）原样写成可读、可改的文本，读回来编成一样的文件。
//!
//! 每一组（计数表的一项）是一节：部件、变形器、弯曲 / 旋转变形器、网格、参数、绘制次序组、胶合写成 `[[组]]`，
//! 一项一张表；别的组写成 `[组]` 下的 `rows`（一行一项的行内表）或 `values`（只有一个字段的组，数值一串）。
//! 字段名就是段的名字（[`raw::SLOTS`]），下标、区间（`*_begin`、`*_count`）照文件原样，`#` 后面是给人看的注释
//! （所属对象、参数名），读的时候不看。运行区（文件里是 0）不写。开关写成 `true` / `false`，种类写成名字，
//! 网格的标志拆成 `blend`、`double_sided`、`inverted_mask`。浮点数写成读回来位模式不变的最短写法。
//!
//! 读：缺字段、多字段、类型不对、值超范围、不认识的节都报错；组里的项数就是计数表的个数。

use std::collections::BTreeMap;
use std::fmt::Write as _;

use anyhow::{Context, Result, bail, ensure};

use super::raw::{self, Column, Elem, GROUPS, Raw};

/// 一项一张表的组。
const TABLES: [usize; 8] = [0, 1, 2, 3, 4, 5, 18, 20];

const BLENDS: [&str; 3] = ["normal", "additive", "multiplicative"];

/// 读回来位模式不变的写法。
pub fn float(x: f32) -> Result<String> {
    if x.is_nan() {
        ensure!(x.to_bits() == f32::NAN.to_bits(), "MOC3: NaN 0x{:08X} cannot be written as text", x.to_bits());
        return Ok("nan".into());
    }
    if x.is_infinite() {
        return Ok(if x > 0.0 { "inf" } else { "-inf" }.into());
    }
    let s = format!("{x:?}");
    if s.parse::<f64>().is_ok_and(|v| (v as f32).to_bits() == x.to_bits()) {
        return Ok(s);
    }
    Ok(format!("{:?}", f64::from(x)))
}

fn quote(s: &str) -> String {
    let mut out = String::from("\"");
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 || c == '\u{7F}' => {
                let _ = write!(out, "\\u{:04X}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// 一组的各段（段号、段），不含运行区。
fn fields(version: u8, group: usize) -> Vec<(usize, &'static raw::Slot)> {
    (2..raw::TABLE)
        .filter(|n| raw::present(version, *n))
        .filter_map(|n| raw::slot(n).map(|s| (n, s)))
        .filter(|(_, s)| s.group == group && s.elem != Elem::Runtime)
        .collect()
}

/// 运行区。
fn runtimes(version: u8, group: usize) -> Vec<usize> {
    (2..raw::TABLE).filter(|n| raw::present(version, *n) && raw::slot(*n).is_some_and(|s| s.group == group && s.elem == Elem::Runtime)).collect()
}

/// 一个值（`i` 是第几项）写成 TOML。网格标志另写。
fn value(r: &Raw, n: usize, s: &raw::Slot, i: usize) -> Result<String> {
    Ok(match (s.elem, r.column(n)?) {
        (Elem::I32, Column::Int(v)) => v[i].to_string(),
        (Elem::Bool, Column::Int(v)) => match v[i] {
            0 => "false".into(),
            1 => "true".into(),
            x => bail!("MOC3: {}.{} {i} is {x} (only 0 and 1 are understood)", GROUPS[s.group], s.field),
        },
        (Elem::Enum(names), Column::Int(v)) => {
            quote(usize::try_from(v[i]).ok().and_then(|k| names.get(k)).with_context(|| format!("MOC3: {}.{} {i} is {}", GROUPS[s.group], s.field, v[i]))?)
        }
        (Elem::F32, Column::Float(v)) => float(v[i])?,
        (Elem::U16, Column::Short(v)) => v[i].to_string(),
        (Elem::Id, Column::Ids(v)) => quote(&v[i]),
        _ => bail!("MOC3: section {n} has the wrong kind of values"),
    })
}

/// 网格标志 → 三个字段。
fn flags(f: u8, i: usize) -> Result<[(&'static str, String); 3]> {
    ensure!(f & !raw::MESH_FLAGS == 0, "MOC3: art mesh {i} flags 0x{f:02X} are not understood");
    let blend = match f & 3 {
        0 => BLENDS[0],
        1 => BLENDS[1],
        2 => BLENDS[2],
        _ => bail!("MOC3: art mesh {i} is both additive and multiplicative"),
    };
    Ok([("blend", quote(blend)), ("double_sided", (f & 4 != 0).to_string()), ("inverted_mask", (f & 8 != 0).to_string())])
}

/// 给人看的注释：各组里某一项从哪开始属于谁。
struct Notes {
    /// 组 → (第几项 → 说明)。
    at: Vec<BTreeMap<usize, Vec<String>>>,
    /// 组 → 第几项 → 这一项的名字（表格组每项的注释）。
    names: Vec<Vec<String>>,
}

impl Notes {
    fn new(r: &Raw) -> Result<Self> {
        let counts = r.counts()?;
        let mut n = Self { at: vec![BTreeMap::new(); 32], names: vec![Vec::new(); 32] };
        let ids = |s: usize| r.ids(s).map(<[String]>::to_vec);
        let (parts, deformers, meshes, params) = (ids(3)?, ids(11)?, ids(33)?, ids(50)?);
        let glues = ids(90)?;
        // 弯曲 / 旋转变形器 → 变形器的名字。
        let (kind, index) = (r.ints(17)?, r.ints(18)?);
        let mut warp = vec![String::new(); counts[2]];
        let mut rot = vec![String::new(); counts[3]];
        for (d, id) in deformers.iter().enumerate() {
            let list = if kind[d] == 0 { &mut warp } else { &mut rot };
            if let Some(x) = usize::try_from(index[d]).ok().and_then(|k| list.get_mut(k)) {
                x.clone_from(id);
            }
        }
        // 参数绑定 → 参数。
        let mut binding_param = vec![String::new(); counts[13]];
        let (pb, pc) = (r.ints(56)?, r.ints(57)?);
        for (p, id) in params.iter().enumerate() {
            for b in range(pb[p], pc[p]) {
                if let Some(x) = binding_param.get_mut(b) {
                    x.clone_from(id);
                }
            }
        }
        // 关键形绑定 → 参数名。
        let (kb, kc, bi) = (r.ints(73)?, r.ints(74)?, r.ints(72)?);
        let binding_names: Vec<String> = (0..counts[12])
            .map(|b| {
                let list: Vec<&str> = range(kb[b], kc[b])
                    .filter_map(|k| bi.get(k))
                    .filter_map(|p| usize::try_from(*p).ok())
                    .filter_map(|p| binding_param.get(p))
                    .map(String::as_str)
                    .collect();
                if list.is_empty() { "—".to_owned() } else { list.join(" × ") }
            })
            .collect();
        n.names[0].clone_from(&parts);
        n.names[1].clone_from(&deformers);
        n.names[2].clone_from(&warp);
        n.names[3].clone_from(&rot);
        n.names[4].clone_from(&meshes);
        n.names[5].clone_from(&params);
        n.names[12] = binding_names;
        n.names[13] = binding_param.clone();
        n.names[20].clone_from(&glues);
        let mut mark = |group: usize, at: i32, what: String| {
            if let Ok(at) = usize::try_from(at) {
                n.at[group].entry(at).or_default().push(what);
            }
        };
        // 关键形、关键形的顶点、颜色。
        let keyforms = [
            (0, 5, 6, &parts, None, None),
            (2, 20, 21, &warp, Some(60), Some(105)),
            (3, 26, 27, &rot, None, Some(106)),
            (4, 35, 36, &meshes, Some(70), Some(107)),
        ];
        for (group, begin, count, names, position, color) in keyforms {
            let kf_group = match group {
                0 => 6,
                2 => 7,
                3 => 8,
                _ => 9,
            };
            let (b, c) = (r.ints(begin)?, r.ints(count)?);
            let colors = color.filter(|s| raw::present(r.version, *s)).map(|s| r.ints(s)).transpose()?;
            let pos = position.map(|s| r.ints(s)).transpose()?;
            for (i, name) in names.iter().enumerate() {
                mark(kf_group, b[i], name.clone());
                if let Some(cb) = colors {
                    mark(23, cb[i], name.clone());
                    mark(24, cb[i], name.clone());
                }
                if let Some(pos) = pos {
                    for (k, kf) in range(b[i], c[i]).enumerate() {
                        if let Some(at) = pos.get(kf) {
                            mark(10, *at, format!("{name} keyform {k}"));
                        }
                    }
                }
            }
        }
        // 网格的贴图坐标、三角形、遮罩。
        let (uv, ib, mb) = (r.ints(44)?, r.ints(45)?, r.ints(47)?);
        for (i, name) in meshes.iter().enumerate() {
            mark(15, uv[i], name.clone());
            mark(16, ib[i], name.clone());
            if r.ints(48)?[i] > 0 {
                mark(17, mb[i], name.clone());
            }
        }
        // 参数：绑定、键。
        let (keys_b, keys_c) = (r.ints(75)?, r.ints(76)?);
        for (p, id) in params.iter().enumerate() {
            if pc[p] > 0 {
                mark(13, pb[p], id.clone());
            }
        }
        for b in 0..counts[13] {
            if keys_c[b] > 0 {
                mark(14, keys_b[b], format!("{} binding", binding_param[b]));
            }
        }
        if raw::present(r.version, 103) {
            let (b, c) = (r.ints(103)?, r.ints(104)?);
            for (p, id) in params.iter().enumerate() {
                if c[p] > 0 {
                    mark(14, b[p], format!("{id} keys"));
                }
            }
        }
        for b in 0..counts[12] {
            if kc[b] > 0 {
                mark(11, kb[b], format!("keyform binding {b}"));
            }
        }
        let (gb, gc) = (r.ints(81)?, r.ints(82)?);
        for g in 0..counts[18] {
            if gc[g] > 0 {
                mark(19, gb[g], format!("group {g}"));
            }
        }
        let (fb, ib2) = (r.ints(92)?, r.ints(96)?);
        for (i, id) in glues.iter().enumerate() {
            mark(22, fb[i], id.clone());
            mark(21, ib2[i], id.clone());
        }
        Ok(n)
    }
}

/// 下标区间（负数、空的给空）。
fn range(begin: i32, count: i32) -> std::ops::Range<usize> {
    match (usize::try_from(begin), usize::try_from(count)) {
        (Ok(b), Ok(c)) => b..b + c,
        _ => 0..0,
    }
}

/// 引用别的组的字段：(字段, 被引用的组)。注释里写上名字。
fn reference(group: usize, field: &str) -> Option<usize> {
    Some(match (group, field) {
        (_, "parent_part") => 0,
        (_, "parent_deformer") => 1,
        (_, "keyform_binding") => 12,
        (20, "art_mesh_a" | "art_mesh_b") => 4,
        _ => return None,
    })
}

fn comment(s: &str) -> String {
    s.replace('\r', "\\r").replace('\n', "\\n")
}

/// 写成 TOML。
pub fn to_toml(r: &Raw) -> Result<String> {
    let counts = r.counts()?;
    let notes = Notes::new(r)?;
    let mut out = String::new();
    let _ = writeln!(out, "#! Live2D moc3（Cubism {}，文件版本 {}）。`#` / `#!` 开头的注释回编时自动忽略。", raw::version_name(r.version), r.version);
    let _ = writeln!(out, "[moc3]\nversion = {}\nbig_endian = {}\n", r.version, r.big_endian);
    let c = &r.canvas;
    ensure!(c.flags & !raw::CANVAS_FLAGS == 0, "MOC3: canvas flags 0x{:02X} are not understood", c.flags);
    let _ = writeln!(
        out,
        "[canvas]\npixels_per_unit = {}\norigin = [{}, {}]\nsize = [{}, {}]\ny_up = {}\n",
        float(c.pixels_per_unit)?,
        float(c.origin[0])?,
        float(c.origin[1])?,
        float(c.size[0])?,
        float(c.size[1])?,
        c.flags & 1 != 0
    );
    for (g, name) in GROUPS.iter().enumerate().take(raw::groups_of(r.version)) {
        let list = fields(r.version, g);
        let n = counts[g];
        let _ = writeln!(out, "#! —— {name}：{n}");
        let label = |i: usize| notes.names[g].get(i).filter(|s| !s.is_empty()).map(|s| format!(" — {}", comment(s))).unwrap_or_default();
        if TABLES.contains(&g) {
            for i in 0..n {
                let _ = writeln!(out, "[[{name}]]  # {i}{}", label(i));
                for (k, s) in &list {
                    if s.elem == Elem::Flags {
                        for (f, v) in flags(r.bytes(*k)?[i], i)? {
                            let _ = writeln!(out, "{f} = {v}");
                        }
                        continue;
                    }
                    let v = value(r, *k, s, i)?;
                    let note = reference(g, s.field)
                        .and_then(|to| {
                            usize::try_from(r.ints(*k).ok()?[i])
                                .ok()
                                .and_then(|x| notes.names[to].get(x))
                                .filter(|s| !s.is_empty())
                                .map(|s| format!("  # {}", comment(s)))
                        })
                        .unwrap_or_default();
                    let _ = writeln!(out, "{} = {v}{note}", s.field);
                }
                out.push('\n');
            }
            continue;
        }
        let _ = writeln!(out, "[{name}]");
        let marks = &notes.at[g];
        if let [(k, s)] = list.as_slice() {
            // 一个字段：一串数，按所属对象分行，一行最多 8 个。
            out.push_str("values = [");
            let mut on_line = 8;
            for i in 0..n {
                if let Some(m) = marks.get(&i) {
                    let _ = write!(out, "\n  # {}", comment(&m.join("、")));
                    on_line = 8;
                }
                if on_line == 8 {
                    out.push_str("\n ");
                    on_line = 0;
                }
                let _ = write!(out, " {},", value(r, *k, s, i)?);
                on_line += 1;
            }
            out.push_str(if n == 0 { "]\n\n" } else { "\n]\n\n" });
            continue;
        }
        out.push_str("rows = [");
        for i in 0..n {
            if let Some(m) = marks.get(&i) {
                let _ = write!(out, "\n  # {}", comment(&m.join("、")));
            }
            out.push_str("\n  { ");
            let cells: Vec<String> = list.iter().map(|(k, s)| Ok(format!("{} = {}", s.field, value(r, *k, s, i)?))).collect::<Result<_>>()?;
            out.push_str(&cells.join(", "));
            out.push_str(" },");
            if let Some(l) = notes.names[g].get(i).filter(|s| !s.is_empty()) {
                let _ = write!(out, "  # {}", comment(l));
            }
        }
        out.push_str(if n == 0 { "]\n\n" } else { "\n]\n\n" });
    }
    Ok(out)
}

fn int(v: &toml::Value, what: &str) -> Result<i64> {
    v.as_integer().with_context(|| format!("{what}: {v} is not an integer"))
}

fn real(v: &toml::Value, what: &str) -> Result<f32> {
    match v {
        toml::Value::Float(f) => Ok(*f as f32),
        toml::Value::Integer(i) => {
            let f = *i as f32;
            ensure!(f.is_finite() && (f as i128) == i128::from(*i), "{what}: {i} is not exactly a 32-bit float");
            Ok(f)
        }
        _ => bail!("{what}: {v} is not a number"),
    }
}

fn boolean(v: &toml::Value, what: &str) -> Result<bool> {
    v.as_bool().with_context(|| format!("{what}: {v} is not true / false"))
}

fn text<'a>(v: &'a toml::Value, what: &str) -> Result<&'a str> {
    v.as_str().with_context(|| format!("{what}: {v} is not a string"))
}

/// 一张表的字段：多的、少的都报错。
fn exactly<'a>(t: &'a toml::Table, keys: &[&str], what: &str) -> Result<Vec<&'a toml::Value>> {
    if let Some(k) = t.keys().find(|k| !keys.contains(&k.as_str())) {
        bail!("{what}: the field {k} is not understood (fields: {})", keys.join(", "));
    }
    keys.iter().map(|k| t.get(*k).with_context(|| format!("{what}: the field {k} is missing"))).collect()
}

/// 一组的值：每段一列。
enum Builder {
    Int(Vec<i32>),
    Float(Vec<f32>),
    Byte(Vec<u8>),
    Short(Vec<u16>),
    Ids(Vec<String>),
}

impl Builder {
    fn new(e: Elem) -> Self {
        match e {
            Elem::F32 => Self::Float(Vec::new()),
            Elem::Flags => Self::Byte(Vec::new()),
            Elem::U16 => Self::Short(Vec::new()),
            Elem::Id => Self::Ids(Vec::new()),
            _ => Self::Int(Vec::new()),
        }
    }

    fn push(&mut self, e: Elem, v: &toml::Value, what: &str) -> Result<()> {
        match (self, e) {
            (Self::Int(list), Elem::I32) => list.push(i32::try_from(int(v, what)?).with_context(|| format!("{what}: {v} is out of range"))?),
            (Self::Int(list), Elem::Bool) => list.push(i32::from(boolean(v, what)?)),
            (Self::Int(list), Elem::Enum(names)) => {
                let s = text(v, what)?;
                let k = names.iter().position(|n| *n == s).with_context(|| format!("{what}: {s:?} is not one of {}", names.join(", ")))?;
                list.push(i32::try_from(k)?);
            }
            (Self::Float(list), Elem::F32) => list.push(real(v, what)?),
            (Self::Short(list), Elem::U16) => list.push(u16::try_from(int(v, what)?).with_context(|| format!("{what}: {v} is out of range 0–65535"))?),
            (Self::Ids(list), Elem::Id) => {
                let s = text(v, what)?;
                ensure!(s.len() < 64 && !s.contains('\0'), "{what}: the name {s:?} is longer than 63 bytes or has a NUL");
                list.push(s.to_owned());
            }
            _ => bail!("{what}: wrong kind of value"),
        }
        Ok(())
    }

    fn done(self) -> Column {
        match self {
            Self::Int(v) => Column::Int(v),
            Self::Float(v) => Column::Float(v),
            Self::Byte(v) => Column::Byte(v),
            Self::Short(v) => Column::Short(v),
            Self::Ids(v) => Column::Ids(v),
        }
    }
}

/// 从 TOML 读回来。
pub fn from_toml(src: &str) -> Result<Raw> {
    let t: toml::Table = toml::from_str(src).context("TOML")?;
    let head = t.get("moc3").and_then(toml::Value::as_table).context("[moc3] is missing")?;
    let h = exactly(head, &["version", "big_endian"], "[moc3]")?;
    let version = u8::try_from(int(h[0], "moc3.version")?)
        .ok()
        .filter(|v| (1..=raw::VERSION).contains(v))
        .with_context(|| format!("moc3.version {} (only 1–{} are understood)", h[0], raw::VERSION))?;
    let big_endian = boolean(h[1], "moc3.big_endian")?;
    let cv = t.get("canvas").and_then(toml::Value::as_table).context("[canvas] is missing")?;
    let c = exactly(cv, &["pixels_per_unit", "origin", "size", "y_up"], "[canvas]")?;
    let pair = |v: &toml::Value, what: &str| -> Result<[f32; 2]> {
        match v.as_array().map(Vec::as_slice) {
            Some([a, b]) => Ok([real(a, what)?, real(b, what)?]),
            _ => bail!("{what}: {v} is not [x, y]"),
        }
    };
    let canvas = raw::Canvas {
        pixels_per_unit: real(c[0], "canvas.pixels_per_unit")?,
        origin: pair(c[1], "canvas.origin")?,
        size: pair(c[2], "canvas.size")?,
        flags: u8::from(boolean(c[3], "canvas.y_up")?),
    };
    let known: Vec<&str> = ["moc3", "canvas"].into_iter().chain(GROUPS.iter().take(raw::groups_of(version)).copied()).collect();
    if let Some(k) = t.keys().find(|k| !known.contains(&k.as_str())) {
        bail!("the section {k} is not understood in version {version}");
    }
    let mut columns: Vec<Option<Column>> = vec![None; raw::TABLE];
    for (g, name) in GROUPS.iter().enumerate().take(raw::groups_of(version)) {
        let list = fields(version, g);
        let mut cols: Vec<Builder> = list.iter().map(|(_, s)| Builder::new(s.elem)).collect();
        let n = if TABLES.contains(&g) {
            let rows = match t.get(*name) {
                None => Vec::new(),
                Some(v) => v.as_array().with_context(|| format!("{name} is not [[{name}]] tables"))?.clone(),
            };
            let keys: Vec<&str> =
                list.iter().flat_map(|(_, s)| if s.elem == Elem::Flags { vec!["blend", "double_sided", "inverted_mask"] } else { vec![s.field] }).collect();
            for (i, row) in rows.iter().enumerate() {
                let what = format!("{name} {i}");
                let row = row.as_table().with_context(|| format!("{what} is not a table"))?;
                exactly(row, &keys, &what)?;
                for ((_, s), col) in list.iter().zip(&mut cols) {
                    if s.elem == Elem::Flags {
                        let b = text(&row["blend"], &format!("{what}.blend"))?;
                        let mut f = u8::try_from(
                            BLENDS.iter().position(|x| *x == b).with_context(|| format!("{what}.blend: {b:?} is not one of {}", BLENDS.join(", ")))?,
                        )?;
                        f |= u8::from(boolean(&row["double_sided"], &format!("{what}.double_sided"))?) << 2;
                        f |= u8::from(boolean(&row["inverted_mask"], &format!("{what}.inverted_mask"))?) << 3;
                        let Builder::Byte(v) = col else { bail!("{what}: flags") };
                        v.push(f);
                        continue;
                    }
                    col.push(s.elem, &row[s.field], &format!("{what}.{}", s.field))?;
                }
            }
            rows.len()
        } else {
            let sec = t.get(*name).with_context(|| format!("[{name}] is missing"))?;
            let sec = sec.as_table().with_context(|| format!("[{name}] is not a table"))?;
            if let [(_, s)] = list.as_slice() {
                let v = exactly(sec, &["values"], &format!("[{name}]"))?;
                let values = v[0].as_array().with_context(|| format!("{name}.values is not an array"))?;
                for (i, x) in values.iter().enumerate() {
                    cols[0].push(s.elem, x, &format!("{name}.values {i}"))?;
                }
                values.len()
            } else {
                let v = exactly(sec, &["rows"], &format!("[{name}]"))?;
                let rows = v[0].as_array().with_context(|| format!("{name}.rows is not an array"))?;
                let keys: Vec<&str> = list.iter().map(|(_, s)| s.field).collect();
                for (i, row) in rows.iter().enumerate() {
                    let what = format!("{name} {i}");
                    let row = row.as_table().with_context(|| format!("{what} is not {{ … }}"))?;
                    let vals = exactly(row, &keys, &what)?;
                    for (((_, s), col), x) in list.iter().zip(&mut cols).zip(vals) {
                        col.push(s.elem, x, &format!("{what}.{}", s.field))?;
                    }
                }
                rows.len()
            }
        };
        for ((k, _), col) in list.iter().zip(cols) {
            columns[*k] = Some(col.done());
        }
        for k in runtimes(version, g) {
            columns[k] = Some(Column::Runtime(n));
        }
    }
    Ok(Raw { version, big_endian, canvas, columns })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip() {
        let b = super::super::moc3::tests::sample();
        let r = Raw::parse(&b).unwrap();
        let text = to_toml(&r).unwrap();
        assert!(text.contains("[[parts]]") && text.contains("id = \"Mesh\"") && text.contains("blend = \"normal\""), "{text}");
        let back = from_toml(&text).unwrap();
        assert_eq!(back, r);
        assert_eq!(back.write().unwrap(), b);
        // 改一个值：编出来的文件跟着变，还能读。
        let edited = text.replacen("max = 1.0", "max = 2.5", 1);
        let m = super::super::moc3::Moc3::from_raw(&from_toml(&edited).unwrap()).unwrap();
        assert_eq!(m.parameters.max[0], 2.5);
        // 多字段、少字段、类型不对、不认识的节：报错。
        for bad in [
            text.replacen("enabled = true", "enabled = 1", 1),
            text.replacen("id = \"Part\"", "id = \"Part\"\nextra = 1", 1),
            text.replacen("id = \"Part\"\n", "", 1),
            format!("{text}\n[nothing]\nx = 1\n"),
            text.replacen("blend = \"normal\"", "blend = \"screen\"", 1),
        ] {
            assert!(from_toml(&bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn floats_keep_their_bits() {
        for x in [0.1f32, 1.0, -0.0, 1e-30, 3.4e38, f32::MIN_POSITIVE, 1.0e-45, 16_777_217.0, f32::INFINITY, f32::NAN] {
            let s = float(x).unwrap();
            let v: toml::Table = toml::from_str(&format!("x = {s}")).unwrap();
            assert_eq!(real(&v["x"], "x").unwrap().to_bits(), x.to_bits(), "{s}");
        }
        assert!(float(f32::from_bits(0x7FC0_0001)).is_err());
        // i64::MAX 不能精确表示为 f32，改 i128 后不再绕过。
        assert!(real(&toml::Value::Integer(i64::MAX), "x").is_err());
        assert!(real(&toml::Value::Integer(16_777_217), "x").is_err());
        assert_eq!(real(&toml::Value::Integer(16_777_216), "x").unwrap(), 16_777_216.0);
    }

    #[test]
    fn escapes_comment_newlines_and_requires_non_table_groups() {
        let b = super::super::moc3::tests::sample();
        let mut r = Raw::parse(&b).unwrap();
        // 含换行的 ID：注释里必须转义成 \n 而不折行破坏 TOML。
        if let Some(Column::Ids(ids)) = r.columns[3].as_mut() {
            ids[0] = "Part\nInjected".to_owned();
        }
        let t = to_toml(&r).unwrap();
        assert!(!t.contains("\nInjected"), "{t}");
        assert_eq!(from_toml(&t).unwrap(), r);

        // 缺少非 TABLES 组（如 [keyform_positions]）必须报错。
        let normal = to_toml(&Raw::parse(&b).unwrap()).unwrap();
        let start = normal.find("[keyform_positions]").unwrap();
        let end = normal[start + 1..].find("\n#! —— ").map(|d| start + 1 + d).unwrap();
        let missing = format!("{}{}", &normal[..start], &normal[end..]);
        assert!(from_toml(&missing).is_err());
    }
}
