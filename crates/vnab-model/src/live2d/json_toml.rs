//! Cubism 的各种 JSON ⇄ TOML。
//!
//! 每种文件有自己的字段表（[`Kind::schema`]，照 Cubism 的规格和样本里 Cubism Editor 写的次序）：不认识的键、
//! 类型不对、缺了必须的键都报错。写 JSON 时按字段表的次序写，键在 TOML 里的次序无所谓。
//!
//! TOML：`[json]` 记排版（BOM、换行、末尾换行），`[data]` 是内容，键名和 JSON 一样。数字照原文：整数写成 TOML 整数，
//! 小数写成 TOML 浮点（原文和 Rust 的最短写法一样时；不一样的，如 `1E-05`，写成带引号的原文）。
//! 动作的 `Segments` 拆成一段一行：`[起点 t, v]`，之后每段 `[种类, t, v, …]`（0 线性、2 步进、3 反步进各 1 点，1 贝塞尔 3 点）。

use std::fmt::Write as _;

use anyhow::{Context, Result, bail, ensure};

use super::json::{self, Json, Style};

/// 值的样子。
#[derive(Debug)]
pub enum Ty {
    Str,
    Num,
    Bool,
    Arr(&'static Ty),
    Obj(&'static [Field]),
    /// 键是名字的对象（`Motions` 的各组）。
    Map(&'static Ty),
    /// 动作曲线的段。
    Segments,
}

#[derive(Debug)]
pub struct Field {
    pub key: &'static str,
    pub ty: Ty,
    pub required: bool,
}

const fn req(key: &'static str, ty: Ty) -> Field {
    Field { key, ty, required: true }
}

const fn opt(key: &'static str, ty: Ty) -> Field {
    Field { key, ty, required: false }
}

use Ty::{Arr, Bool, Map, Num, Obj, Segments, Str};

const ID_NAME: &[Field] = &[req("Id", Str), req("Name", Str)];
const XY: &[Field] = &[req("X", Num), req("Y", Num)];
const RANGE: &[Field] = &[req("Minimum", Num), req("Default", Num), req("Maximum", Num)];
const TARGET_ID: &[Field] = &[req("Target", Str), req("Id", Str)];

const MODEL3: &[Field] = &[
    req("Version", Num),
    req(
        "FileReferences",
        Obj(&[
            req("Moc", Str),
            opt("Textures", Arr(&Str)),
            opt("Physics", Str),
            opt("Pose", Str),
            opt("UserData", Str),
            opt("DisplayInfo", Str),
            opt("Expressions", Arr(&Obj(&[req("Name", Str), req("File", Str)]))),
            opt("Motions", Map(&Arr(&Obj(&[req("File", Str), opt("Sound", Str), opt("FadeInTime", Num), opt("FadeOutTime", Num)])))),
        ]),
    ),
    opt("Groups", Arr(&Obj(&[req("Target", Str), req("Name", Str), req("Ids", Arr(&Str))]))),
    opt("HitAreas", Arr(&Obj(ID_NAME))),
    opt(
        "Layout",
        Obj(&[
            opt("CenterX", Num),
            opt("CenterY", Num),
            opt("X", Num),
            opt("Y", Num),
            opt("Width", Num),
            opt("Height", Num),
            opt("Left", Num),
            opt("Right", Num),
            opt("Top", Num),
            opt("Bottom", Num),
        ]),
    ),
];

const MOTION3: &[Field] = &[
    req("Version", Num),
    req(
        "Meta",
        Obj(&[
            req("Duration", Num),
            req("Fps", Num),
            opt("FadeInTime", Num),
            opt("FadeOutTime", Num),
            req("Loop", Bool),
            opt("AreBeziersRestricted", Bool),
            req("CurveCount", Num),
            req("TotalSegmentCount", Num),
            req("TotalPointCount", Num),
            opt("UserDataCount", Num),
            opt("TotalUserDataSize", Num),
        ]),
    ),
    req("Curves", Arr(&Obj(&[req("Target", Str), req("Id", Str), opt("FadeInTime", Num), opt("FadeOutTime", Num), req("Segments", Segments)]))),
    opt("UserData", Arr(&Obj(&[req("Time", Num), req("Value", Str)]))),
];

const PHYSICS3: &[Field] = &[
    req("Version", Num),
    req(
        "Meta",
        Obj(&[
            req("PhysicsSettingCount", Num),
            req("TotalInputCount", Num),
            req("TotalOutputCount", Num),
            req("VertexCount", Num),
            opt("Fps", Num),
            req("EffectiveForces", Obj(&[req("Gravity", Obj(XY)), req("Wind", Obj(XY))])),
            opt("PhysicsDictionary", Arr(&Obj(ID_NAME))),
        ]),
    ),
    req(
        "PhysicsSettings",
        Arr(&Obj(&[
            req("Id", Str),
            req("Input", Arr(&Obj(&[req("Source", Obj(TARGET_ID)), req("Weight", Num), req("Type", Str), req("Reflect", Bool)]))),
            req(
                "Output",
                Arr(&Obj(&[
                    req("Destination", Obj(TARGET_ID)),
                    req("VertexIndex", Num),
                    req("Scale", Num),
                    req("Weight", Num),
                    req("Type", Str),
                    req("Reflect", Bool),
                ])),
            ),
            req("Vertices", Arr(&Obj(&[req("Position", Obj(XY)), req("Mobility", Num), req("Delay", Num), req("Acceleration", Num), req("Radius", Num)]))),
            req("Normalization", Obj(&[req("Position", Obj(RANGE)), req("Angle", Obj(RANGE))])),
        ])),
    ),
];

const POSE3: &[Field] = &[req("Type", Str), opt("FadeInTime", Num), req("Groups", Arr(&Arr(&Obj(&[req("Id", Str), req("Link", Arr(&Str))]))))];

const EXP3: &[Field] =
    &[req("Type", Str), opt("FadeInTime", Num), opt("FadeOutTime", Num), opt("Parameters", Arr(&Obj(&[req("Id", Str), req("Value", Num), opt("Blend", Str)])))];

const USERDATA3: &[Field] = &[
    req("Version", Num),
    req("Meta", Obj(&[req("UserDataCount", Num), req("TotalUserDataSize", Num)])),
    req("UserData", Arr(&Obj(&[req("Target", Str), req("Id", Str), req("Value", Str)]))),
];

const GROUPED: &[Field] = &[req("Id", Str), req("GroupId", Str), req("Name", Str)];

const CDI3: &[Field] = &[
    req("Version", Num),
    opt("Parameters", Arr(&Obj(GROUPED))),
    opt("ParameterGroups", Arr(&Obj(GROUPED))),
    opt("Parts", Arr(&Obj(ID_NAME))),
    opt("CombinedParameters", Arr(&Arr(&Str))),
];

/// 认得的 JSON 文件。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Model,
    Motion,
    Physics,
    Pose,
    Expression,
    UserData,
    DisplayInfo,
}

impl Kind {
    pub const ALL: [Self; 7] = [Self::Model, Self::Motion, Self::Physics, Self::Pose, Self::Expression, Self::UserData, Self::DisplayInfo];

    /// 文件名的后缀。
    pub fn suffix(self) -> &'static str {
        match self {
            Self::Model => ".model3.json",
            Self::Motion => ".motion3.json",
            Self::Physics => ".physics3.json",
            Self::Pose => ".pose3.json",
            Self::Expression => ".exp3.json",
            Self::UserData => ".userdata3.json",
            Self::DisplayInfo => ".cdi3.json",
        }
    }

    /// 按文件名（不分大小写）。
    pub fn of(name: &str) -> Option<Self> {
        let b = name.as_bytes();
        Self::ALL.into_iter().find(|k| {
            let s = k.suffix().as_bytes();
            b.len() >= s.len() && b[b.len() - s.len()..].eq_ignore_ascii_case(s)
        })
    }

    pub fn schema(self) -> &'static [Field] {
        match self {
            Self::Model => MODEL3,
            Self::Motion => MOTION3,
            Self::Physics => PHYSICS3,
            Self::Pose => POSE3,
            Self::Expression => EXP3,
            Self::UserData => USERDATA3,
            Self::DisplayInfo => CDI3,
        }
    }
}

/// 照字段表核对（不认识的键、类型不对、缺了必须的报错）。
pub fn check(v: &Json, fields: &[Field], at: &str) -> Result<()> {
    let Json::Obj(list) = v else { bail!("{at}: not an object") };
    for (k, _) in list {
        ensure!(fields.iter().any(|f| f.key == k), "{at}: the key {k} is not understood");
    }
    for f in fields {
        match v.get(f.key) {
            Some(x) => check_ty(x, &f.ty, &format!("{at}.{}", f.key))?,
            None => ensure!(!f.required, "{at}: the key {} is missing", f.key),
        }
    }
    Ok(())
}

fn check_ty(v: &Json, ty: &Ty, at: &str) -> Result<()> {
    match (ty, v) {
        (Str, Json::Str(_)) | (Num, Json::Num(_)) | (Bool, Json::Bool(_)) => Ok(()),
        (Arr(t), Json::Arr(list)) => list.iter().enumerate().try_for_each(|(i, x)| check_ty(x, t, &format!("{at}[{i}]"))),
        (Obj(fields), Json::Obj(_)) => check(v, fields, at),
        (Map(t), Json::Obj(list)) => list.iter().try_for_each(|(k, x)| check_ty(x, t, &format!("{at}.{k}"))),
        (Segments, Json::Arr(list)) => {
            ensure!(list.iter().all(|x| matches!(x, Json::Num(_))), "{at}: segments must be numbers");
            segments(list, at).map(drop)
        }
        _ => bail!("{at}: expected {}", ty_name(ty)),
    }
}

fn ty_name(t: &Ty) -> &'static str {
    match t {
        Str => "a string",
        Num => "a number",
        Bool => "true / false",
        Arr(_) | Segments => "an array",
        Obj(_) | Map(_) => "an object",
    }
}

/// 段的种类 → 点数。
fn points_of(kind: &str, at: &str) -> Result<usize> {
    Ok(match kind {
        "0" | "2" | "3" => 1,
        "1" => 3,
        k => bail!("{at}: segment type {k} is not understood"),
    })
}

/// 拆段：起点（2 个数），之后每段：种类 + 点。
fn segments<'a>(list: &'a [Json], at: &str) -> Result<Vec<&'a [Json]>> {
    ensure!(list.len() >= 2, "{at}: a curve needs a first point");
    let mut out = vec![&list[..2]];
    let mut i = 2;
    while i < list.len() {
        let Json::Num(k) = &list[i] else { bail!("{at}: segment type is not a number") };
        let n = points_of(k, at)?;
        let end = i + 1 + n * 2;
        ensure!(end <= list.len(), "{at}: the last segment is cut off");
        out.push(&list[i..end]);
        i = end;
    }
    Ok(out)
}

fn bare(k: &str) -> bool {
    !k.is_empty() && k.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_' || c == b'-')
}

fn key(k: &str) -> String {
    if bare(k) { k.to_owned() } else { toml_str(k) }
}

fn toml_str(s: &str) -> String {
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

/// TOML 浮点的写法（Rust 的最短写法，整数加 `.0`）。
fn float_text(f: f64) -> String {
    let s = format!("{f}");
    if s.contains(['.', 'e', 'E']) || !f.is_finite() { s } else { format!("{s}.0") }
}

/// 数字原文 → TOML：整数、浮点，或者带引号的原文。
fn number(t: &str) -> String {
    let integer = !t.contains(['.', 'e', 'E']);
    if integer {
        if t.parse::<i64>().is_ok_and(|i| i.to_string() == t) {
            return t.to_owned();
        }
    } else if t.parse::<f64>().is_ok_and(|f| float_text(f) == t) {
        return t.to_owned();
    }
    toml_str(t)
}

/// 小对象（最多 3 个字段，都是字符串、数字、开关）写成行内表；对象数组、别的对象分节。
fn inline(v: &Json, ty: &Ty) -> bool {
    match ty {
        Obj(fields) => fields.len() <= 3 && fields.iter().all(|f| matches!(f.ty, Str | Num | Bool)),
        Arr(Obj(_)) => v.as_arr().is_empty(),
        Map(_) => false,
        _ => true,
    }
}

/// 一行的写法。
fn one_line(v: &Json, ty: &Ty, indent: usize) -> Result<String> {
    Ok(match (ty, v) {
        (Str, Json::Str(s)) => toml_str(s),
        (Num, Json::Num(n)) => number(n),
        (Bool, Json::Bool(b)) => b.to_string(),
        (Segments, Json::Arr(list)) => {
            let pad = "  ".repeat(indent + 1);
            let mut s = String::from("[");
            for seg in segments(list, "Segments")? {
                let nums: Vec<String> = seg.iter().map(|x| if let Json::Num(n) = x { number(n) } else { String::new() }).collect();
                let _ = write!(s, "\n{pad}[{}],", nums.join(", "));
            }
            s.push_str(&format!("\n{}]", "  ".repeat(indent)));
            s
        }
        (Arr(t), Json::Arr(list)) => {
            if list.is_empty() {
                return Ok("[]".into());
            }
            let items: Vec<String> = list.iter().map(|x| one_line(x, t, indent + 1)).collect::<Result<_>>()?;
            if matches!(t, Obj(_) | Arr(_)) || items.iter().map(String::len).sum::<usize>() > 80 {
                let pad = "  ".repeat(indent + 1);
                format!("[\n{}\n{}]", items.iter().map(|x| format!("{pad}{x},")).collect::<Vec<_>>().join("\n"), "  ".repeat(indent))
            } else {
                format!("[{}]", items.join(", "))
            }
        }
        (Obj(fields), Json::Obj(_)) => {
            let cells: Vec<String> =
                fields.iter().filter_map(|f| v.get(f.key).map(|x| Ok(format!("{} = {}", key(f.key), one_line(x, &f.ty, indent)?)))).collect::<Result<_>>()?;
            format!("{{ {} }}", cells.join(", "))
        }
        (Map(t), Json::Obj(list)) => {
            let cells: Vec<String> = list.iter().map(|(k, x)| Ok(format!("{} = {}", key(k), one_line(x, t, indent)?))).collect::<Result<_>>()?;
            format!("{{ {} }}", cells.join(", "))
        }
        _ => bail!("{} does not match its schema", ty_name(ty)),
    })
}

/// 写一个对象：先是一行的字段，再是分节的子对象、对象数组。`path` 是节名。
fn table(out: &mut String, path: &str, v: &Json, fields: &[Field]) -> Result<()> {
    let mut later = Vec::new();
    for f in fields {
        let Some(x) = v.get(f.key) else { continue };
        if let (Map(t), Json::Obj(list)) = (&f.ty, x) {
            later.push((f, x, Some((t, list))));
        } else if inline(x, &f.ty) {
            let _ = writeln!(out, "{} = {}", key(f.key), one_line(x, &f.ty, 0)?);
        } else {
            later.push((f, x, None));
        }
    }
    for (f, x, map) in later {
        let sub = format!("{path}.{}", key(f.key));
        match (&f.ty, x, map) {
            (_, _, Some((t, list))) => {
                // 键是名字的对象：一个键一行，次序照原样。
                let _ = writeln!(out, "\n[{sub}]");
                for (k, item) in list {
                    let _ = writeln!(out, "{} = {}", key(k), one_line(item, t, 0)?);
                }
            }
            (Obj(sf), _, None) => {
                let _ = writeln!(out, "\n[{sub}]");
                table(out, &sub, x, sf)?;
            }
            (Arr(Obj(sf)), Json::Arr(list), None) => {
                for item in list {
                    let _ = writeln!(out, "\n[[{sub}]]");
                    table(out, &sub, item, sf)?;
                }
            }
            _ => bail!("{sub}: cannot be written"),
        }
    }
    Ok(())
}

/// JSON 文件 → TOML 文本。不认识的键、写回后与原 JSON 语义不一致（有数据丢失）都报错；
/// 若仅在空白、缩进或键序上与 Cubism 排版不同，则通过 `serde_json::Value` 语义等值校验后放行。
pub fn to_toml(kind: Kind, b: &[u8]) -> Result<String> {
    let (v, style) = json::parse(b)?;
    check(&v, kind.schema(), "")?;
    let mut out = String::new();
    let _ = writeln!(out, "#! Live2D {}（键名和 JSON 一样；改完用 l2d import 编回 JSON）", kind.suffix().trim_start_matches('.'));
    let _ = writeln!(
        out,
        "[json]\nbom = {}\nnewline = \"{}\"\nfinal_newline = {}\n\n[data]",
        style.bom,
        if style.crlf { "crlf" } else { "lf" },
        style.final_newline
    );
    table(&mut out, "data", &v, kind.schema())?;
    // 读回来再写一遍：先走逐字节快路径；仅排版 / 键序差异时回退到 serde_json::Value 语义等价校验，确保零数据丢失。
    let again = from_toml(kind, &out)?;
    if again != b {
        let orig_val: serde_json::Value = super::json(b).context("JSON: original file is not valid JSON")?;
        let back_val: serde_json::Value = super::json(&again).context("JSON: roundtrip output is not valid JSON")?;
        if orig_val != back_val {
            let at = again.iter().zip(b).position(|(x, y)| x != y).unwrap_or(again.len().min(b.len()));
            bail!("JSON: written back it differs semantically from the file at byte {at}");
        }
    }
    Ok(out)
}

fn from_value(v: &toml::Value, ty: &Ty, at: &str) -> Result<Json> {
    Ok(match (ty, v) {
        (Str, toml::Value::String(s)) => Json::Str(s.clone()),
        (Num, toml::Value::Integer(i)) => Json::Num(i.to_string()),
        (Num, toml::Value::Float(f)) => {
            ensure!(f.is_finite(), "{at}: {f} is not a JSON number");
            Json::Num(float_text(*f))
        }
        (Num, toml::Value::String(s)) => {
            ensure!(json::is_number(s), "{at}: {s:?} is not a number");
            Json::Num(s.clone())
        }
        (Bool, toml::Value::Boolean(b)) => Json::Bool(*b),
        (Segments, toml::Value::Array(list)) => {
            ensure!(!list.is_empty(), "{at}: a curve needs a first point");
            let mut out = Vec::new();
            for (i, seg) in list.iter().enumerate() {
                let nums = seg.as_array().with_context(|| format!("{at}[{i}]: a segment is [type, t, v, …]"))?;
                for (k, n) in nums.iter().enumerate() {
                    out.push(from_value(n, &Num, &format!("{at}[{i}][{k}]"))?);
                }
                let want = if i == 0 {
                    2
                } else {
                    let Some(Json::Num(k)) = out.get(out.len() - nums.len()) else { bail!("{at}[{i}]: empty segment") };
                    1 + points_of(k, &format!("{at}[{i}]"))? * 2
                };
                ensure!(nums.len() == want, "{at}[{i}]: {} numbers, this segment needs {want}", nums.len());
            }
            Json::Arr(out)
        }
        (Arr(t), toml::Value::Array(list)) => Json::Arr(list.iter().enumerate().map(|(i, x)| from_value(x, t, &format!("{at}[{i}]"))).collect::<Result<_>>()?),
        (Obj(fields), toml::Value::Table(t)) => from_table(t, fields, at)?,
        (Map(ty), toml::Value::Table(t)) => Json::Obj(t.iter().map(|(k, x)| Ok((k.clone(), from_value(x, ty, &format!("{at}.{k}"))?))).collect::<Result<_>>()?),
        _ => bail!("{at}: expected {}", ty_name(ty)),
    })
}

fn from_table(t: &toml::Table, fields: &[Field], at: &str) -> Result<Json> {
    for k in t.keys() {
        ensure!(fields.iter().any(|f| f.key == k), "{at}: the key {k} is not understood");
    }
    let mut out = Vec::new();
    for f in fields {
        match t.get(f.key) {
            Some(x) => out.push((f.key.to_owned(), from_value(x, &f.ty, &format!("{at}.{}", f.key))?)),
            None => ensure!(!f.required, "{at}: the key {} is missing", f.key),
        }
    }
    Ok(Json::Obj(out))
}

/// TOML 文本 → JSON 文件。
pub fn from_toml(kind: Kind, src: &str) -> Result<Vec<u8>> {
    let t: toml::Table = toml::from_str(src).context("TOML")?;
    for k in t.keys() {
        ensure!(k == "json" || k == "data", "the section {k} is not understood");
    }
    let s = t.get("json").and_then(toml::Value::as_table).context("[json] is missing")?;
    for k in s.keys() {
        ensure!(["bom", "newline", "final_newline"].contains(&k.as_str()), "json.{k} is not understood");
    }
    let flag = |k: &str| s.get(k).and_then(toml::Value::as_bool).with_context(|| format!("json.{k} must be true / false"));
    let crlf = match s.get("newline").and_then(toml::Value::as_str) {
        Some("lf") => false,
        Some("crlf") => true,
        _ => bail!("json.newline must be \"lf\" or \"crlf\""),
    };
    let style = Style { bom: flag("bom")?, crlf, final_newline: flag("final_newline")? };
    let data = t.get("data").and_then(toml::Value::as_table).context("[data] is missing")?;
    json::write(&from_table(data, kind.schema(), "data")?, style)
}

/// `Meta` 里的计数和内容不一致的地方：（键, 写的, 实际）。动作：曲线数、段数、点数（每条曲线的起点 1 个，
/// 每段线性 / 步进 / 反步进 1 个、贝塞尔 3 个）、用户数据的条数和字节数（各 `Value` 的 UTF-8 字节数之和）；
/// userdata3 同样；physics3：组数、输入数、输出数、顶点数。编回时照写的写，不一致的只提醒。
pub fn meta_problems(kind: Kind, b: &[u8]) -> Result<Vec<(String, String, String)>> {
    let v = read(kind, b)?;
    let meta = v.get("Meta");
    let mut out = Vec::new();
    let mut want = |key: &str, actual: usize| {
        if let Some(Json::Num(n)) = meta.and_then(|m| m.get(key))
            && n.parse::<usize>().ok() != Some(actual)
        {
            out.push((key.to_owned(), n.clone(), actual.to_string()));
        }
    };
    let user = |v: &Json| -> (usize, usize) {
        let list = v.get("UserData").map(Json::as_arr).unwrap_or_default();
        (list.len(), list.iter().filter_map(|u| u.get("Value")?.as_str()).map(str::len).sum())
    };
    match kind {
        Kind::Motion => {
            let curves = v.get("Curves").map(Json::as_arr).unwrap_or_default();
            let (mut segs, mut points) = (0, 0);
            for c in curves {
                let list = segments(c.get("Segments").map(Json::as_arr).unwrap_or_default(), "Segments")?;
                segs += list.len() - 1;
                points += 1 + list.iter().skip(1).map(|s| (s.len() - 1) / 2).sum::<usize>();
            }
            want("CurveCount", curves.len());
            want("TotalSegmentCount", segs);
            want("TotalPointCount", points);
            let (n, size) = user(&v);
            want("UserDataCount", n);
            want("TotalUserDataSize", size);
        }
        Kind::UserData => {
            let (n, size) = user(&v);
            want("UserDataCount", n);
            want("TotalUserDataSize", size);
        }
        Kind::Physics => {
            let list = v.get("PhysicsSettings").map(Json::as_arr).unwrap_or_default();
            let sum = |k: &str| list.iter().map(|s| s.get(k).map(Json::as_arr).unwrap_or_default().len()).sum::<usize>();
            want("PhysicsSettingCount", list.len());
            want("TotalInputCount", sum("Input"));
            want("TotalOutputCount", sum("Output"));
            want("VertexCount", sum("Vertices"));
        }
        _ => {}
    }
    Ok(out)
}

/// 读一个 JSON 文件并核对字段表（模型、信息流用）。
pub fn read(kind: Kind, b: &[u8]) -> Result<Json> {
    let (v, _) = json::parse(b)?;
    check(&v, kind.schema(), "")?;
    Ok(v)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cubism(v: &str) -> Vec<u8> {
        let (j, _) = json::parse(v.as_bytes()).unwrap();
        json::write(&j, Style::default()).unwrap()
    }

    #[test]
    fn every_kind_round_trips() {
        let samples = [
            (
                Kind::Model,
                r#"{"Version":3,"FileReferences":{"Moc":"a.moc3","Textures":["t/0.png"],"Physics":"a.physics3.json","Motions":{"":[{"File":"m.motion3.json","FadeInTime":0.05}],"Idle":[]}},"Groups":[{"Target":"Parameter","Name":"EyeBlink","Ids":[]}],"HitAreas":[]}"#,
            ),
            (
                Kind::Motion,
                r#"{"Version":3,"Meta":{"Duration":3.13,"Fps":60.0,"Loop":true,"AreBeziersRestricted":false,"CurveCount":1,"TotalSegmentCount":2,"TotalPointCount":5,"UserDataCount":1,"TotalUserDataSize":3},"Curves":[{"Target":"Parameter","Id":"P","Segments":[0,-1,1,0.2,-1,0.4,-0.9,0.6,-0.7,0,3.133,1E-05]}],"UserData":[{"Time":0.5,"Value":"a\nb"}]}"#,
            ),
            (
                Kind::Physics,
                r#"{"Version":3,"Meta":{"PhysicsSettingCount":1,"TotalInputCount":1,"TotalOutputCount":1,"VertexCount":2,"EffectiveForces":{"Gravity":{"X":0,"Y":-1},"Wind":{"X":0,"Y":0}},"PhysicsDictionary":[{"Id":"PhysicsSetting1","Name":"髪"}]},"PhysicsSettings":[{"Id":"PhysicsSetting1","Input":[{"Source":{"Target":"Parameter","Id":"ParamAngleX"},"Weight":60,"Type":"X","Reflect":false}],"Output":[{"Destination":{"Target":"Parameter","Id":"ParamHair"},"VertexIndex":1,"Scale":1.5,"Weight":100,"Type":"Angle","Reflect":false}],"Vertices":[{"Position":{"X":0,"Y":0},"Mobility":1,"Delay":1,"Acceleration":1,"Radius":0},{"Position":{"X":0,"Y":10},"Mobility":0.95,"Delay":0.9,"Acceleration":1.5,"Radius":10}],"Normalization":{"Position":{"Minimum":-10,"Default":0,"Maximum":10},"Angle":{"Minimum":-10,"Default":0,"Maximum":10}}}]}"#,
            ),
            (Kind::Pose, r#"{"Type":"Live2D Pose","FadeInTime":0.5,"Groups":[[{"Id":"PartArmA","Link":[]},{"Id":"PartArmB","Link":["PartHand"]}]]}"#),
            (Kind::Expression, r#"{"Type":"Live2D Expression","Parameters":[{"Id":"P","Value":0,"Blend":"Add"}]}"#),
            (Kind::UserData, r#"{"Version":3,"Meta":{"UserDataCount":1,"TotalUserDataSize":6},"UserData":[{"Target":"ArtMesh","Id":"A","Value":"mosaic"}]}"#),
            (
                Kind::DisplayInfo,
                r#"{"Version":3,"Parameters":[{"Id":"P","GroupId":"","Name":"角度"}],"Parts":[{"Id":"Part","Name":"体"}],"CombinedParameters":[["P","Q"]]}"#,
            ),
        ];
        for (kind, text) in samples {
            let b = cubism(text);
            let t = to_toml(kind, &b).unwrap_or_else(|e| panic!("{kind:?}: {e:#}"));
            assert_eq!(from_toml(kind, &t).unwrap(), b, "{kind:?}\n{t}");
        }
        // 不认识的键、缺键、类型不对、段不完整：报错。
        for (kind, bad) in [
            (Kind::Expression, r#"{"Type":"x","Glow":1}"#),
            (Kind::Expression, r#"{"Parameters":[]}"#),
            (Kind::UserData, r#"{"Version":"3","Meta":{"UserDataCount":0,"TotalUserDataSize":0},"UserData":[]}"#),
            (
                Kind::Motion,
                r#"{"Version":3,"Meta":{"Duration":1,"Fps":30,"Loop":true,"CurveCount":1,"TotalSegmentCount":1,"TotalPointCount":2},"Curves":[{"Target":"Parameter","Id":"P","Segments":[0,1,1,0.5]}]}"#,
            ),
        ] {
            assert!(to_toml(kind, &cubism(bad)).is_err(), "{bad}");
        }
        // 非 Cubism 排版（紧凑单行、空格缩进、不同键序）语义无损时放行，且写回语义一致。
        for relaxed in [
            r#"{"Parameters":[],"Type":"x"}"#.as_bytes(),
            b"{\n  \"Type\": \"Live2D Expression\",\n  \"Parameters\": [\n    { \"Value\": 0.5, \"Id\": \"P\" }\n  ]\n}\n",
        ] {
            let t = to_toml(Kind::Expression, relaxed).unwrap();
            let back = from_toml(Kind::Expression, &t).unwrap();
            let orig_v: serde_json::Value = serde_json::from_slice(relaxed).unwrap();
            let back_v: serde_json::Value = serde_json::from_slice(&back).unwrap();
            assert_eq!(orig_v, back_v);
        }
        // 改了段：跟着变。
        let b = cubism(samples[1].1);
        let t = to_toml(Kind::Motion, &b).unwrap().replace("[0, 3.133, \"1E-05\"]", "[0, 3.5, 2]");
        let j = String::from_utf8(from_toml(Kind::Motion, &t).unwrap()).unwrap();
        assert!(j.contains("\t\t\t\t3.5,\n\t\t\t\t2\n"), "{j}");
        // 空 Segments = [] 必须报错。
        let empty_seg = to_toml(Kind::Motion, &b).unwrap();
        let s0 = empty_seg.find("Segments = [").unwrap();
        let s1 = empty_seg[s0..].find("\n]").unwrap() + s0 + 2;
        let bad_seg = format!("{}Segments = []{}", &empty_seg[..s0], &empty_seg[s1..]);
        assert!(from_toml(Kind::Motion, &bad_seg).is_err());
        // MODEL3.Layout 支持 Left / Right / Top / Bottom。
        let with_layout =
            cubism(r#"{"Version":3,"FileReferences":{"Moc":"a.moc3"},"Layout":{"CenterX":0,"CenterY":0,"Left":-1,"Right":1,"Top":1,"Bottom":-1}}"#);
        let lt = to_toml(Kind::Model, &with_layout).unwrap();
        assert_eq!(from_toml(Kind::Model, &lt).unwrap(), with_layout);
    }
}
