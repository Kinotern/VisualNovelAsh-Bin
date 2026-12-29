//! 立绘定义（`.sinfo`）：每个服装、差分、表情显示哪些图层。照游戏的 `standinformation.tjs`（`loadStandInfo` 读文件）、
//! `standlayer.tjs`（`setDress`、`setPose`、`setFace` 选图层）、`standimage.tjs`（`getFaceNames` 等）：
//! 先全部隐藏（组都显示），再显示公共的、服装的、差分的、表情的图层。
//!
//! ```text
//! common 图层                              var  变量  数
//! dress  服装  base  图层                  rename  dress|diff|pose|face  新名  旧名
//! dress  服装  diff  差分  图层  表情的组   dress  服装  diffface  差分  默认表情
//! face   表情  图层  条件                  target  对象
//! addgroup 组  add  追加  图层  条件
//! ```
//!
//! 名字都按小写比。表情的名字后面可以写对象：`@服装`、`#差分`、`#差分@服装`（名字前加 `!` 是除了它，后面加 `*` 是开头相同）。
//! 条件是游戏的 TJS 式子，在定义的变量（`var`、条件里出现的 `…eye` 是 2、`…lip` 是 0）和 `dress`、`pose` 里求值；
//! `eye2` 是 `(int)eye==+2` 的简写。追加的图层（脸红等）由剧本逐次指定，默认不显示。
//! 引擎不认的行（第一列不是这些命令的）它不管，这里也不管；引擎认而这里没做的（
//! `ondress`、`onpose`、`onface`、图层名后面带 `$条件` 的）报错。

use std::collections::BTreeMap;

use anyhow::{Context, Result, bail, ensure};

use crate::pimg::Pimg;
use crate::tjs::ast::{Binary, Expr, Unary, Value as Const};
use crate::tjsdata::{self, Data};

/// 一个差分：显示的图层、表情的组、默认表情（`diffface`）。
#[derive(Debug, Clone, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
struct Pose {
    name: String,
    layers: Vec<String>,
    folder: Option<String>,
    default_face: Option<String>,
}

/// 一个服装。
#[derive(Debug, Clone, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
struct Dress {
    name: String,
    base: Vec<String>,
    poses: Vec<Pose>,
}

/// 带对象、条件的一个图层。
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
struct Item {
    layer: String,
    target: Option<String>,
    cond: Option<String>,
}

/// 表情、追加：名字和各图层。
#[derive(Debug, Clone, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
struct Named {
    name: String,
    items: Vec<Item>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Sinfo {
    commons: Vec<String>,
    dresses: Vec<Dress>,
    faces: Vec<Named>,
    /// 追加的组，各组的追加。
    adds: Vec<(String, Vec<Named>)>,
    variables: BTreeMap<String, i64>,
    face_groups: Vec<(String, Vec<Named>)>,
    face_aliases: Vec<(String, Vec<String>)>,
}

/// `.stand` 里的一项（`getChStandInfo`）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StandEntry {
    /// 姿势的名字（`name`，没写的是 `filename`）。
    pub name: String,
    /// 图的名字（`filename`，小写）。
    pub filename: String,
    /// 写了的 `sinfo`（没写的定义文件是 `<filename>.sinfo`，那个不在就是 `<filename>_info.txt`）。
    pub sinfo: Option<String>,
    /// 字典中的其余附加键（如 `xoffset`、`yoffset` 等），保持文件顺序。
    pub extra: Vec<(String, String)>,
}

fn format_data(v: &Data) -> String {
    match v {
        Data::Void => "void".to_owned(),
        Data::Int(n) => n.to_string(),
        Data::Real(f) => f.to_string(),
        Data::Str(s) => s.clone(),
        Data::Array(a) => format!("[{}]", a.iter().map(format_data).collect::<Vec<_>>().join(", ")),
        Data::Dict(d) => format!("%[{}]", d.iter().map(|(k, v)| format!("{k}=>{}", format_data(v))).collect::<Vec<_>>().join(", ")),
    }
}

/// `.stand`（`Scripts.evalStorage` 读的数组，每项一个字典；空的、`name`、`filename` 都没有的不要）。
pub fn stand_entries(t: &str) -> Result<Vec<StandEntry>> {
    let Data::Array(list) = tjsdata::parse(t)? else { bail!("{}", tr!(".stand 不是数组", ".stand is not an array")) };
    let mut out = Vec::new();
    for item in list.iter().filter(|x| x.truthy()) {
        let text = |k: &str| -> Result<Option<String>> {
            match item.get(k) {
                None | Some(Data::Void) => Ok(None),
                Some(Data::Str(s)) => Ok(Some(s.clone()).filter(|s| !s.is_empty())),
                Some(other) => bail!("{}", trf!(".stand 的 {k} 不是字串：{other:?}", ".stand {k} is not a string: {other:?}")),
            }
        };
        let (name, filename) = (text("name")?, text("filename")?);
        let Some(shown) = filename.clone().or_else(|| name.clone()) else { continue };
        let filename = filename.with_context(|| trf!(".stand 的 {shown} 没有 filename", ".stand entry {shown} has no filename"))?;
        let extra = match item {
            Data::Dict(pairs) => pairs
                .iter()
                .filter(|(k, v)| !matches!(k.as_str(), "name" | "filename" | "sinfo") && !matches!(v, Data::Void))
                .map(|(k, v)| (k.clone(), format_data(v)))
                .collect(),
            _ => Vec::new(),
        };
        out.push(StandEntry { name: name.unwrap_or_else(|| filename.clone()), filename: filename.to_lowercase(), sinfo: text("sinfo")?, extra });
    }
    Ok(out)
}

/// 生成 `.stand` 清单的结构化检视报告（包含每个姿势的 `filename`、`sinfo` 与 `xoffset`/`yoffset` 等附加键）。
#[must_use]
pub fn inspect_stand(entries: &[StandEntry]) -> vnab_core::inspect::InspectReport {
    use vnab_core::inspect::{InspectReport, MetaSection};

    let mut rep = InspectReport::default();
    let mut sec = MetaSection::new("stand", tr!("立绘清单（.stand）", "Stand List (.stand)"));
    sec.push(tr!("姿势数", "Entries"), entries.len().to_string());
    for e in entries {
        let mut parts = vec![e.filename.clone()];
        if let Some(s) = &e.sinfo {
            parts.push(format!("sinfo={s}"));
        }
        let extra_str = e.extra.iter().map(|(k, v)| format!("{k}={v}")).collect::<Vec<_>>().join(", ");
        if extra_str.is_empty() {
            sec.push(e.name.clone(), parts.join(" · "));
        } else {
            sec.push_detail(e.name.clone(), format!("{} ({extra_str})", parts.join(" · ")), extra_str);
        }
    }
    rep.push_section(sec);
    rep
}

/// `.stand` 里的图的名字（小写），按姿势的次序。
#[cfg(test)]
pub fn stand_files(t: &str) -> Result<Vec<String>> {
    Ok(stand_entries(t)?.into_iter().map(|e| e.filename).collect())
}

/// 名字带的对象：`表情#差分@服装` → (表情, `#差分@服装`)。
fn targeted(name: &str) -> (&str, &str) {
    let at = name.find('#').filter(|&n| n > 0).or_else(|| name.find('@').filter(|&n| n > 0));
    name.split_at(at.unwrap_or(name.len()))
}

/// 对象的一段和名字对不匹配（`foreMatch`）。
fn fits(want: &str, name: &str) -> bool {
    let (not, want) = want.strip_prefix('!').map_or((false, want), |w| (true, w));
    not != want.strip_suffix('*').map_or_else(|| want == name, |w| name.starts_with(w))
}

/// 这套服装、差分用不用得上（`setCondVisibleInfo`）。
fn applies(target: Option<&str>, dress: &str, pose: &str) -> bool {
    let Some(target) = target else { return true };
    match (target.strip_prefix('#'), target.strip_prefix('@')) {
        (Some(t), _) => match t.split_once('@') {
            Some((p, d)) => fits(d, dress) && fits(p, pose),
            None => fits(t, pose),
        },
        (_, Some(d)) => fits(d, dress),
        _ => false,
    }
}

/// 条件的写法整理（`checkLayCond`）：`eye2` 换成 `(int)eye==+2`；`名字 ==`、`名字 !=` 第一处的名字以 `lip` 结尾的默认 0、
/// 以 `eye` 结尾的默认 2。
fn lay_cond(vars: &mut BTreeMap<String, i64>, cond: &str) -> String {
    let n = cond.len();
    let cond = if n >= 4
        && let Some((h, d)) = cond.split_at_checked(n - 1)
        && matches!(d, "0" | "1" | "2")
        && (h.ends_with("lip") || h.ends_with("eye"))
    {
        format!("(int){h}==+{d}")
    } else {
        cond.to_owned()
    };
    // /(\w+) *(==|!=)/ 的第一处。
    let word = |c: u8| c.is_ascii_alphanumeric() || c == b'_';
    let b = cond.as_bytes();
    let mut at = 0;
    while at < b.len() {
        if !word(b[at]) {
            at += 1;
            continue;
        }
        let start = at;
        while at < b.len() && word(b[at]) {
            at += 1;
        }
        let rest = cond.get(at..).unwrap_or_default().trim_start_matches(' ');
        if rest.starts_with("==") || rest.starts_with("!=") {
            let name = cond.get(start..at).unwrap_or_default();
            if name.ends_with("lip") {
                vars.entry(name.to_owned()).or_insert(0);
            } else if name.ends_with("eye") {
                vars.entry(name.to_owned()).or_insert(2);
            }
        }
    }
    cond
}

/// 条件里的值。
#[derive(Debug, Clone, PartialEq)]
enum V {
    Int(i64),
    Str(String),
}

impl V {
    fn truthy(&self) -> bool {
        match self {
            V::Int(n) => *n != 0,
            V::Str(s) => !s.is_empty(),
        }
    }
}

/// 在定义的变量和 `dress`、`pose` 里求条件（`Scripts.eval(cond, , , variables)`）。别的变量、不支持的写法报错。
fn eval(e: &Expr, vars: &BTreeMap<String, i64>, dress: &str, pose: &str) -> Result<V> {
    let go = |x: &Expr| eval(x, vars, dress, pose);
    Ok(match e {
        Expr::Const(Const::Int(n)) => V::Int(*n),
        Expr::Const(Const::Str(s)) => V::Str(s.clone()),
        Expr::Symbol(s) if s == "dress" => V::Str(dress.to_owned()),
        Expr::Symbol(s) if s == "pose" => V::Str(pose.to_owned()),
        Expr::Symbol(s) => V::Int(
            *vars
                .get(s)
                .with_context(|| trf!("条件用到了立绘定义以外的变量 {s}（要剧本才定得了）", "the condition uses {s}, which the stand does not define"))?,
        ),
        Expr::Unary(op, x) => match (op, go(x)?) {
            (Unary::Not, v) => V::Int(i64::from(!v.truthy())),
            (Unary::Minus, V::Int(n)) => V::Int(n.saturating_neg()),
            (Unary::Plus | Unary::Int, V::Int(n)) => V::Int(n),
            (Unary::Plus | Unary::Int, V::Str(s)) => V::Int(s.trim().parse().with_context(|| s.clone())?),
            (op, v) => bail!("{}", trf!("条件里不支持的运算 {op:?} {v:?}", "unsupported operation {op:?} {v:?} in a condition")),
        },
        Expr::Binary(Binary::And, a, b) => V::Int(i64::from(go(a)?.truthy() && go(b)?.truthy())),
        Expr::Binary(Binary::Or, a, b) => V::Int(i64::from(go(a)?.truthy() || go(b)?.truthy())),
        Expr::Binary(op, a, b) => {
            use std::cmp::Ordering::{Equal, Greater, Less};
            let (a, b) = (go(a)?, go(b)?);
            let order = match (&a, &b) {
                (V::Int(x), V::Int(y)) => x.cmp(y),
                (V::Str(x), V::Str(y)) => x.cmp(y),
                _ => bail!("{}", trf!("条件里数和字串比较：{a:?} {b:?}", "a condition compares a number with a string: {a:?} {b:?}")),
            };
            V::Int(i64::from(match op {
                Binary::Eq | Binary::DiscEq => order == Equal,
                Binary::Ne | Binary::DiscNe => order != Equal,
                Binary::Lt => order == Less,
                Binary::Gt => order == Greater,
                Binary::Le => order != Greater,
                Binary::Ge => order != Less,
                op => bail!("{}", trf!("条件里不支持的运算 {op:?}", "unsupported operation {op:?} in a condition")),
            }))
        }
        other => bail!("{}", trf!("条件里不支持的写法 {other:?}", "unsupported expression {other:?} in a condition")),
    })
}

fn holds(cond: Option<&str>, vars: &BTreeMap<String, i64>, dress: &str, pose: &str) -> Result<bool> {
    let Some(c) = cond.filter(|c| !c.is_empty()) else { return Ok(true) };
    let e = crate::tjs::parser::expression(c).with_context(|| trf!("条件 {c}", "condition {c}"))?;
    Ok(eval(&e, vars, dress, pose).with_context(|| trf!("条件 {c}", "condition {c}"))?.truthy())
}

/// 第 n 列（没有的给空）。
fn col<'a>(c: &[&'a str], n: usize) -> &'a str {
    c.get(n).copied().unwrap_or_default()
}

impl Sinfo {
    pub fn parse(t: &str) -> Result<Self> {
        let mut out = Self::default();
        let mut target: Option<String> = None;
        for (row, line) in t.trim_start_matches('\u{FEFF}').lines().enumerate() {
            let c: Vec<&str> = line.split('\t').collect();
            if col(&c, 0).starts_with('#') {
                continue;
            }
            out.line(&c, &mut target).with_context(|| trf!("第 {} 行：{line}", "line {}: {line}", row + 1))?;
        }
        Ok(out)
    }

    fn line(&mut self, c: &[&str], target: &mut Option<String>) -> Result<()> {
        let low = |n: usize| col(c, n).to_lowercase();
        // 名字带的对象，没有的用 `target` 行定的。
        let named = |n: usize, target: &Option<String>| {
            let full = low(n);
            let (name, own) = targeted(&full);
            let t = if own.is_empty() { target.clone() } else { Some(own.to_owned()) };
            (name.to_owned(), t.filter(|t| !t.is_empty()))
        };
        match low(0).as_str() {
            "rename" if !col(c, 2).is_empty() && !col(c, 3).is_empty() => {
                let (new, old) = (low(2), low(3));
                match col(c, 1) {
                    "dress" => self.dresses.iter_mut().filter(|d| d.name == old).for_each(|d| d.name.clone_from(&new)),
                    "pose" | "diff" => self.dresses.iter_mut().flat_map(|d| &mut d.poses).filter(|p| p.name == old).for_each(|p| p.name.clone_from(&new)),
                    "face" => {
                        self.faces.iter_mut().filter(|f| f.name == old).for_each(|f| f.name.clone_from(&new));
                        for p in self.dresses.iter_mut().flat_map(|d| &mut d.poses) {
                            if p.default_face.as_deref() == Some(old.as_str()) {
                                p.default_face = Some(new.clone());
                            }
                        }
                    }
                    _ => {}
                }
            }
            "common" => self.commons.push(col(c, 1).to_owned()),
            "dress" => {
                let name = low(1);
                if !self.dresses.iter().any(|d| d.name == name) {
                    self.dresses.push(Dress { name: name.clone(), ..Dress::default() });
                }
                let d = self.dresses.iter_mut().rfind(|d| d.name == name).context(tr!("未找到服装项", "dress entry not found"))?;
                match low(2).as_str() {
                    "base" => d.base.push(col(c, 3).to_owned()),
                    kind @ ("pose" | "diff" | "diffface") => {
                        let pose = low(3);
                        if !d.poses.iter().any(|p| p.name == pose) {
                            d.poses.push(Pose { name: pose.clone(), ..Pose::default() });
                        }
                        let p = d.poses.iter_mut().rfind(|p| p.name == pose).context(tr!("未找到姿势项", "pose entry not found"))?;
                        if kind == "diffface" {
                            let face = col(c, 4).trim();
                            if !face.is_empty() {
                                p.default_face = Some(face.to_lowercase());
                            }
                        } else {
                            p.layers.push(col(c, 4).to_owned());
                            if c.len() >= 6 {
                                p.folder = Some(col(c, 5).to_owned());
                            }
                        }
                    }
                    _ => {}
                }
                *target = None;
            }
            "target" => *target = Some(low(1)),
            "face" => {
                let (name, t) = named(1, target);
                if !self.faces.iter().any(|f| f.name == name) {
                    self.faces.push(Named { name: name.clone(), items: Vec::new() });
                }
                if low(2) == "action" {
                    return Ok(());
                }
                let n = if low(2) == "base" { 3 } else { 2 };
                let cond = c.get(n + 1).map(|x| lay_cond(&mut self.variables, x));
                let f = self.faces.iter_mut().rfind(|f| f.name == name).context(tr!("未找到表情项", "face entry not found"))?;
                f.items.push(Item { layer: col(c, n).to_owned(), target: t, cond });
            }
            "facegroup" => self.face_groups.push((low(1), Vec::new())),
            "fgname" => {
                let (name, t) = named(1, target);
                let group = self
                    .face_groups
                    .iter()
                    .rposition(|(g, _)| name.starts_with(g.as_str()))
                    .with_context(|| trf!("表情部件 {name} 没有对应的 facegroup", "face part {name} has no matching facegroup"))?;
                let layer = c.get(2).map_or_else(|| name.clone(), |s| (*s).to_owned());
                let cond = c.get(3).map(|s| lay_cond(&mut self.variables, s));
                // Native fgNameMap interns each name globally, not once per row.
                let existing = self.face_groups.iter().position(|(_, list)| list.iter().any(|f| f.name == name));
                let list = &mut self.face_groups[existing.unwrap_or(group)].1;
                if !list.iter().any(|f| f.name == name) {
                    list.push(Named { name: name.clone(), items: Vec::new() });
                }
                let f = list.iter_mut().find(|f| f.name == name).context("face group entry missing")?;
                f.items.push(Item { layer, target: t, cond });
            }
            "fgalias" => self.face_aliases.push((low(1), c.iter().skip(2).map(|s| s.to_lowercase()).collect())),
            "addgroup" => self.adds.push((low(1), Vec::new())),
            "add" => {
                let (name, t) = named(1, target);
                let group = self.adds.iter().rposition(|(g, _)| name.starts_with(g.as_str()));
                let group = group.with_context(|| trf!("追加 {name} 没有对应的 addgroup", "add {name} has no matching addgroup"))?;
                let layer = if c.len() > 2 { col(c, 2).to_owned() } else { name.clone() };
                let cond = c.get(3).map(|x| lay_cond(&mut self.variables, x));
                let list = &mut self.adds.get_mut(group).context(tr!("未找到追加组", "addgroup not found"))?.1;
                if !list.iter().any(|a| a.name == name) {
                    list.push(Named { name: name.clone(), items: Vec::new() });
                }
                let a = list.iter_mut().rfind(|a| a.name == name).context(tr!("未找到追加项", "add entry not found"))?;
                a.items.push(Item { layer, target: t, cond });
            }
            "var" if !col(c, 1).is_empty() => {
                let n = col(c, 2).trim();
                let v = n.parse().with_context(|| trf!("变量的值不是整数：{n}", "variable value is not an integer: {n}"))?;
                self.variables.insert(col(c, 1).to_owned(), v);
            }
            cmd @ ("ondress" | "onpose" | "onface") => {
                bail!("{}", trf!("不支持立绘定义的 {cmd}", "the stand definition command {cmd} is not supported"))
            }
            _ => {}
        }
        Ok(())
    }

    /// 能画的服装、差分（`updateImage` 两样都要有；没有差分的服装画不出来，不列）。
    pub fn dresses(&self) -> Vec<(String, String)> {
        self.dresses.iter().flat_map(|d| d.poses.iter().map(|p| (d.name.clone(), p.name.clone()))).collect()
    }

    /// Complete small products; bounded single-axis coverage for large products.
    /// Every generated entry picks at most one option from each face group.
    pub fn faces(&self, _dress: &str, _diff: &str) -> Vec<String> {
        const MAX_COMBINATIONS: usize = 4096;
        let defaults: Vec<String> = self.face_groups.iter().map(|(_, fs)| fs.first().map_or(String::new(), |f| f.name.clone())).collect();
        let count = self.face_groups.iter().try_fold(1usize, |n, (_, fs)| n.checked_mul(fs.len().max(1)));
        let mut grouped = Vec::new();
        if !defaults.is_empty() {
            if count.is_some_and(|n| n <= MAX_COMBINATIONS) {
                let mut choices = vec![Vec::<String>::new()];
                for (_, fs) in &self.face_groups {
                    let options: Vec<String> = if fs.is_empty() { vec![String::new()] } else { fs.iter().map(|f| f.name.clone()).collect() };
                    choices = choices
                        .into_iter()
                        .flat_map(|prefix| {
                            options.iter().map(move |name| {
                                let mut next = prefix.clone();
                                next.push(name.clone());
                                next
                            })
                        })
                        .collect();
                }
                grouped.extend(choices.into_iter().map(|xs| xs.join(":")));
            } else {
                grouped.push(defaults.join(":"));
                for (g, (_, fs)) in self.face_groups.iter().enumerate() {
                    for f in fs {
                        let mut xs = defaults.clone();
                        xs[g] = f.name.clone();
                        grouped.push(xs.join(":"));
                    }
                }
            }
        }
        let mut out: Vec<String> = self.faces.iter().map(|f| f.name.clone()).collect();
        out.extend(grouped);
        // Alias presets use the baseline for groups not mentioned by the preset.
        for (_, names) in &self.face_aliases {
            let mut xs = defaults.clone();
            for name in names {
                if let Some((g, _)) = self.grouped_face(name) {
                    xs[g] = name.clone();
                }
            }
            if !xs.is_empty() {
                out.push(xs.join(":"));
            }
        }
        let mut seen = std::collections::BTreeSet::new();
        out.retain(|n| seen.insert(n.clone()));
        out
    }

    /// Independent axes, in native declaration order. Empty groups keep their slot.
    pub(crate) fn face_group_options(&self) -> Vec<(String, Vec<String>)> {
        self.face_groups.iter().map(|(name, fs)| (name.clone(), fs.iter().map(|f| f.name.clone()).collect())).collect()
    }

    pub(crate) fn default_grouped_face(&self) -> Option<String> {
        (!self.face_groups.is_empty()).then(|| self.face_groups.iter().map(|(_, fs)| fs.first().map_or("", |f| f.name.as_str())).collect::<Vec<_>>().join(":"))
    }

    /// Restore a complete state; reject truncated keys and foreign/out-of-range options.
    pub(crate) fn selected_grouped_face(&self, selected: &[usize]) -> Result<String> {
        ensure!(!self.face_groups.is_empty() && selected.len() == self.face_groups.len(), "invalid face group count");
        let mut names = Vec::with_capacity(selected.len());
        for ((group, fs), &n) in self.face_groups.iter().zip(selected) {
            if fs.is_empty() {
                ensure!(n == 0, "invalid empty face group choice");
                names.push("");
            } else {
                names.push(fs.get(n).with_context(|| format!("invalid face choice: {group}/{n}"))?.name.as_str());
            }
        }
        Ok(names.join(":"))
    }

    pub(crate) fn face_presets(&self) -> Vec<String> {
        self.faces.iter().map(|f| f.name.clone()).chain(self.face_aliases.iter().map(|(name, _)| name.clone())).collect()
    }

    pub(crate) fn selected_face_preset(&self, n: usize) -> Option<String> {
        if let Some(f) = self.faces.get(n) {
            return Some(f.name.clone());
        }
        let (_, parts) = self.face_aliases.get(n.checked_sub(self.faces.len())?)?;
        let mut selected = vec![0; self.face_groups.len()];
        for name in parts {
            if let Some((group, _)) = self.grouped_face(name) {
                selected[group] = self.face_groups[group].1.iter().position(|f| f.name == *name)?;
            }
        }
        self.selected_grouped_face(&selected).ok()
    }

    fn grouped_face(&self, name: &str) -> Option<(usize, &Named)> {
        self.face_groups.iter().enumerate().find_map(|(i, (_, fs))| fs.iter().find(|f| f.name == name).map(|f| (i, f)))
    }

    /// 全部 `diffface` 默认表情定义：`(服装, 差分, 默认表情)`。
    #[must_use]
    pub fn diff_faces(&self) -> Vec<(String, String, String)> {
        self.dresses
            .iter()
            .flat_map(|d| d.poses.iter().filter_map(move |p| p.default_face.as_ref().map(|f| (d.name.clone(), p.name.clone(), f.clone()))))
            .collect()
    }

    /// 全部 `addgroup` / `add` 追加组定义：`(组名, 追加项名称列表)`。
    #[must_use]
    pub fn add_groups(&self) -> Vec<(String, Vec<String>)> {
        self.adds.iter().map(|(g, items)| (g.clone(), items.iter().map(|a| a.name.clone()).collect())).collect()
    }

    /// 生成 `.sinfo` 立绘定义的结构化检视报告（公共层、服装/差分、`diffface` 默认表情、表情、`addgroup`/`add`、变量）。
    #[must_use]
    pub fn inspect_report(&self) -> vnab_core::inspect::InspectReport {
        use vnab_core::inspect::{InspectReport, MetaSection};

        let mut rep = InspectReport::default();
        let mut sec = MetaSection::new("sinfo", tr!("立绘定义（.sinfo）", "Stand Definition (.sinfo)"));
        if !self.commons.is_empty() {
            sec.push_detail("common", self.commons.len().to_string(), self.commons.join(", "));
        }
        sec.push(tr!("服装", "Dresses"), self.dresses.len().to_string());
        for d in &self.dresses {
            let poses: Vec<String> = d
                .poses
                .iter()
                .map(|p| {
                    let mut s = p.name.clone();
                    if let Some(df) = &p.default_face {
                        s.push_str(&format!(" [diffface={df}]"));
                    }
                    if let Some(dir) = &p.folder {
                        s.push_str(&format!(" (dir={dir})"));
                    }
                    s
                })
                .collect();
            let detail = if d.base.is_empty() { poses.join(", ") } else { format!("base: {} | poses: {}", d.base.join(", "), poses.join(", ")) };
            sec.push_detail(format!("dress:{}", d.name), d.poses.len().to_string(), detail);
        }
        for (name, parts) in &self.face_groups {
            sec.push_detail(format!("facegroup:{name}"), parts.len().to_string(), parts.iter().map(|p| p.name.as_str()).collect::<Vec<_>>().join(", "));
        }
        let diff_faces = self.diff_faces();
        if !diff_faces.is_empty() {
            let mut df_sec = MetaSection::new("sinfo_diffface", tr!("差分默认表情（diffface）", "Diff Default Faces (diffface)"));
            for (d, p, f) in diff_faces {
                df_sec.push(format!("{d}/{p}"), f);
            }
            rep.push_section(df_sec);
        }
        if !self.faces.is_empty() {
            let names: Vec<&str> = self.faces.iter().map(|f| f.name.as_str()).collect();
            sec.push_detail(tr!("表情", "Faces"), self.faces.len().to_string(), names.join(", "));
        }
        if !self.variables.is_empty() {
            let vars = self.variables.iter().map(|(k, v)| format!("{k}={v}")).collect::<Vec<_>>().join(", ");
            sec.push("var", vars);
        }
        rep.push_section(sec);

        if !self.adds.is_empty() {
            let mut add_sec = MetaSection::new("sinfo_adds", tr!("追加图层组（addgroup / add）", "Additional Layers (addgroup / add)"));
            for (grp, list) in &self.adds {
                let summary: Vec<String> = list
                    .iter()
                    .map(|a| {
                        let layers: Vec<String> = a
                            .items
                            .iter()
                            .map(|it| {
                                let mut s = it.layer.clone();
                                if let Some(t) = &it.target {
                                    s.push_str(t);
                                }
                                if let Some(c) = &it.cond {
                                    s.push_str(&format!(" [{c}]"));
                                }
                                s
                            })
                            .collect();
                        format!("{} -> {}", a.name, layers.join("+"))
                    })
                    .collect();
                add_sec.push_detail(format!("addgroup:{grp}"), list.len().to_string(), summary.join("; "));
            }
            rep.push_section(add_sec);
        }

        rep
    }

    /// Explicit definitions win over animation-rest defaults from envinit.
    pub(crate) fn init_action_defaults(&mut self, defaults: &BTreeMap<String, i64>) {
        for (name, value) in defaults {
            self.variables.entry(name.clone()).or_insert(*value);
        }
    }

    pub fn is_empty(&self) -> bool {
        self.dresses.is_empty() && self.faces.is_empty() && self.face_groups.is_empty()
    }

    /// 显示哪些图层：服装、差分、表情（空的是不选表情）。
    ///
    /// 定义里写的图层名在图里没有的什么也不显示：引擎的 `setVisible` 查不到就不做（`setVisibleInfo(void)`），
    /// 游戏也拿这个当“不显示”用（服装写 `ダミー`）。
    pub fn shown(&self, p: &Pimg, dress: &str, pose: &str, face: &str) -> Result<Vec<bool>> {
        let names = Names::new(p);
        // hideAll：图层都隐藏，组都显示。
        let mut own: Vec<bool> = p.layers.iter().map(|l| l.is_group()).collect();
        let mut show = |n: Option<usize>| {
            if let Some(v) = n.and_then(|n| own.get_mut(n)) {
                *v = true;
            }
        };
        let plain = |layer: &str| -> Result<Option<usize>> {
            ensure!(!layer.contains('$'), "{}", trf!("图层 {layer} 带的条件要用游戏变量，静态定不了", "layer {layer} has a condition on game variables"));
            Ok(names.find(layer))
        };
        let d = self.dresses.iter().find(|d| d.name == dress).with_context(|| trf!("没有服装 {dress}", "no dress {dress}"))?;
        let pz = d.poses.iter().find(|x| x.name == pose).with_context(|| trf!("服装 {dress} 没有差分 {pose}", "dress {dress} has no pose {pose}"))?;
        for l in self.commons.iter().chain(&d.base).chain(&pz.layers) {
            show(plain(l)?);
        }
        if !face.is_empty() {
            let mut selected = Vec::new();
            if let Some(f) = self.faces.iter().find(|f| f.name == face) {
                selected.extend(f.items.iter());
            } else {
                let tokens: Vec<&str> = self
                    .face_aliases
                    .iter()
                    .rev()
                    .find(|(n, _)| n == face)
                    .map_or_else(|| face.split(':').collect(), |(_, ns)| ns.iter().map(String::as_str).collect());
                let mut groups = BTreeMap::new();
                for token in tokens.into_iter().filter(|s| !s.is_empty()) {
                    let (g, part) = self.grouped_face(token).with_context(|| trf!("没有表情 {token}", "no face {token}"))?;
                    groups.insert(g, part);
                }
                for f in groups.values() {
                    selected.extend(f.items.iter());
                }
            }
            for item in selected.into_iter().filter(|i| applies(i.target.as_deref(), dress, pose)) {
                if !holds(item.cond.as_deref(), &self.variables, dress, pose)? {
                    continue;
                }
                // 差分写了表情的组的，先在组里找全名（`setFaceVisible`）。
                let inside = pz.folder.as_ref().and_then(|d| names.full(&format!("{d}/{}", item.layer)));
                match inside {
                    Some(n) => show(Some(n)),
                    None => show(plain(&item.layer)?),
                }
            }
        }
        Ok(p.shown_with(&own))
    }
}

/// 图层的名字（`initLayers`）：全名是 `组/组/图层`（各段的 `/` 换成 `_`）；只写名字的先找组再找图层；同名的是后面的。
struct Names<'a> {
    p: &'a Pimg,
    paths: Vec<String>,
}

fn path_name(s: &str) -> String {
    s.replace('/', "_")
}

impl<'a> Names<'a> {
    fn new(p: &'a Pimg) -> Self {
        let path = |mut n: usize| {
            let mut out = Vec::new();
            while let Some(l) = p.layers.get(n) {
                out.push(path_name(&l.name));
                match p.parent(n).filter(|_| out.len() <= p.layers.len()) {
                    Some(up) => n = up,
                    None => break,
                }
            }
            out.reverse();
            out.join("/")
        };
        Self { p, paths: (0..p.layers.len()).map(path).collect() }
    }

    fn last(&self, group: bool, test: impl Fn(usize) -> bool) -> Option<usize> {
        (0..self.paths.len()).filter(|&n| self.p.layers.get(n).is_some_and(|l| l.is_group() == group)).rfind(|&n| test(n))
    }

    /// 全名（`layerFullnames`：先填组、后填图层，图层顶掉同名的组）。
    fn full(&self, name: &str) -> Option<usize> {
        let test = |n: usize| self.paths.get(n).is_some_and(|p| p == name);
        self.last(false, test).or_else(|| self.last(true, test))
    }

    /// `getPropInfo`：全名，组的名字，图层的名字。
    fn find(&self, name: &str) -> Option<usize> {
        let bare = |n: usize| self.p.layers.get(n).is_some_and(|l| l.name == name || path_name(&l.name) == name);
        self.full(name).or_else(|| self.last(true, bare)).or_else(|| self.last(false, bare))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pimg::Layer;

    fn layer(id: i64, name: &str, group: Option<i64>, kind: i64) -> Layer {
        Layer {
            id,
            name: name.to_owned(),
            left: 0,
            top: 0,
            width: 1,
            height: 1,
            opacity: 255,
            visible: true,
            kind,
            blend: 13,
            group,
            image: id,
            resource: (kind == 0).then(|| id.to_string()),
            same_image: None,
            diff: Vec::new(),
            extra: Vec::new(),
        }
    }

    #[test]
    fn grouped_expressions_are_exclusive_and_keep_conditions() {
        let s = Sinfo::parse("dress\tD\tdiff\tP\tbody\nfacegroup\tempty\nfacegroup\teye\nfacegroup\tmouth\nfgname\teye1\topen\teye2\nfgname\teye1\tclosed\teye0\nfgname\teye2\tangry\nfgname\tmouth1\tstill\tlip0\nfgname\tmouth1\ttalking\tlip1\nfgname\tmouth2\tsmile\nfgalias\thappy\teye1\tmouth1\tmouth2\n").unwrap();
        let p = Pimg {
            width: 1,
            height: 1,
            layers: ["body", "open", "closed", "angry", "still", "talking", "smile"].iter().enumerate().map(|(i, n)| layer(i as i64, n, None, 0)).collect(),
            extra: vec![],
            unused: vec![],
            skipped: vec![],
        };
        let mut animated = Sinfo::parse("dress\td\tdiff\tp\tbody\nface\tf\topen\teyeb==2\nvar\teye\t0\n").unwrap();
        assert!(animated.shown(&p, "d", "p", "f").is_err());
        animated.init_action_defaults(&BTreeMap::from([("eyeb".into(), 2), ("eye".into(), 2)]));
        assert!(animated.shown(&p, "d", "p", "f").unwrap()[1]);
        assert_eq!(animated.variables["eye"], 0);
        let faces = s.faces("d", "p");
        assert_eq!(faces.len(), 4);
        let shown = s.shown(&p, "d", "p", ":eye1:mouth1").unwrap();
        assert_eq!(shown, [true, true, false, false, true, false, false]);
        let shown = s.shown(&p, "d", "p", "happy").unwrap();
        assert_eq!(shown, [true, true, false, false, false, false, true]);
        assert!(s.shown(&p, "d", "p", "unknown").is_err());
    }

    #[test]
    fn huge_face_products_cover_each_option_without_exploding() {
        let mut text = "dress\td\tdiff\tp\tbody\n".to_owned();
        for group in ["a", "b", "c", "d"] {
            text.push_str(&format!("facegroup\t{group}\n"));
            for n in 0..20 {
                text.push_str(&format!("fgname\t{group}{n}\tlayer{n}\n"));
            }
        }
        let s = Sinfo::parse(&text).unwrap();
        let faces = s.faces("d", "p");
        assert_eq!(faces.len(), 77); // one baseline plus nineteen changes per group
        for group in ["a", "b", "c", "d"] {
            for n in 0..20 {
                assert!(faces.iter().any(|f| f.split(':').any(|v| v == format!("{group}{n}"))));
            }
        }
        assert!(faces.iter().all(|f| f.split(':').count() == 4));
    }

    #[test]
    fn definitions_are_read() {
        let s = Sinfo::parse(
            "#dress\tx\ndress\t制服\tbase\t体\ndress\t制服\tdiff\t基本\t制服\ndress\t裸\tbase\t体\nface\t笑\t表情/笑\nface\t怒\t表情/怒\naddgroup\t頬\nadd\t頬（赤）\t頬\n01_タイトル\tx\n",
        )
        .unwrap();
        // 没有差分的服装画不出来。
        assert_eq!(s.dresses(), [("制服".to_owned(), "基本".to_owned())]);
        assert_eq!(s.faces("裸", ""), ["笑", "怒"]);
        assert!(!s.is_empty() && Sinfo::parse("").unwrap().is_empty());
        let s = Sinfo::parse("dress\tA\tdiff\tp\tx\nface\tf@A\ta\nface\tf@B\tb\nface\tg#p*@!A\tc\nrename\tdress\tC\ta\nrename\tface\tF\tf\n").unwrap();
        assert_eq!((s.dresses(), s.faces("", "")), (vec![("c".to_owned(), "p".to_owned())], vec!["f".to_owned(), "g".to_owned()]));
        // 引擎认而这里没做的、找不到组的追加、坏的变量报错。
        for bad in ["fgname\tx\n", "ondress\tx\n", "add\t頬\t頬\n", "var\teye\tx\n"] {
            assert!(Sinfo::parse(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn stand_lists() {
        let t = "[\n%[\n \"filename\"=>\"A_a\",\n \"xoffset\"=>-3,\n \"yoffset\"=>12\n],%[\"name\"=>\"b\", \"filename\"=>\"B\", \"sinfo\"=>\"x\"],void]";
        assert_eq!(stand_files(t).unwrap(), ["a_a", "b"]);
        let entries = stand_entries(t).unwrap();
        assert_eq!(entries[0].extra, vec![("xoffset".into(), "-3".into()), ("yoffset".into(), "12".into())]);
        assert_eq!(entries[1], StandEntry { name: "b".into(), filename: "b".into(), sinfo: Some("x".into()), extra: Vec::new() });
        let rep = inspect_stand(&entries);
        let sec = rep.sections.iter().find(|s| s.id == "stand").unwrap();
        assert!(sec.rows.iter().any(|r| r.value.contains("xoffset=-3") && r.value.contains("yoffset=12")));
        assert!(stand_files("[f()]").is_err() && stand_files("%[]").is_err() && stand_files("[%[\"name\"=>\"x\"]]").is_err());
    }

    #[test]
    fn diffface_and_addgroup_inspect() {
        let s = Sinfo::parse(
            "dress\t制服\tdiff\t基本\t制服\t表情组\n\
            dress\t制服\tdiffface\t基本\t通常\n\
            face\t通常\t笑\n\
            addgroup\t頬\n\
            add\t頬赤\t頬/赤\teye2\n",
        )
        .unwrap();
        assert_eq!(s.diff_faces(), vec![("制服".into(), "基本".into(), "通常".into())]);
        assert_eq!(s.add_groups(), vec![("頬".into(), vec!["頬赤".into()])]);
        let rep = s.inspect_report();
        assert!(rep.sections.iter().any(|sec| sec.id == "sinfo_diffface" && sec.rows.iter().any(|r| r.key == "制服/基本" && r.value == "通常")));
        assert!(rep.sections.iter().any(|sec| sec.id == "sinfo_adds" && sec.rows.iter().any(|r| r.key == "addgroup:頬" && r.detail.as_deref().is_some_and(|d| d.contains("頬赤")))));
    }

    #[test]
    fn conditions() {
        let mut v = BTreeMap::new();
        assert_eq!(lay_cond(&mut v, "eye2"), "(int)eye==+2");
        assert_eq!(lay_cond(&mut v, "lefteye1"), "(int)lefteye==+1");
        assert_eq!(lay_cond(&mut v, "mylip != 1"), "mylip != 1");
        assert_eq!(v, BTreeMap::from([("eye".to_owned(), 2), ("lefteye".to_owned(), 2), ("mylip".to_owned(), 0)]));
        // 显式 var 不被 lay_cond 默认值覆盖，且复合条件中的所有变量都补齐默认值。
        let mut v2 = BTreeMap::from([("eye".to_owned(), 1)]);
        lay_cond(&mut v2, "eye == 2 && lip == 0");
        assert_eq!(v2, BTreeMap::from([("eye".to_owned(), 1), ("lip".to_owned(), 0)]));
        let ok = |c: &str| holds(Some(c), &v, "制服", "基本").unwrap();
        assert!(ok("(int)eye==+2") && ok("eye==2&&mylip!=1||x>3") && !ok("eye<2") && ok("dress==\"制服\"") && ok("!(eye==1)"));
        assert!(holds(Some("f.x"), &v, "", "").is_err() && holds(Some("other==1"), &v, "", "").is_err() && holds(Some("eye=="), &v, "", "").is_err());
        assert!(holds(None, &v, "", "").unwrap());
    }

    #[test]
    fn layers_are_chosen() {
        let p = Pimg {
            width: 1,
            height: 1,
            layers: vec![
                layer(1, "笑a", Some(9), 0),
                layer(2, "笑b", Some(9), 0),
                layer(3, "笑a", Some(8), 0),
                layer(4, "服", None, 0),
                layer(5, "水着", None, 0),
                layer(6, "影", None, 0),
                layer(8, "別", None, 2),
                layer(9, "表情", None, 2),
            ],
            extra: Vec::new(),
            unused: Vec::new(),
            skipped: Vec::new(),
        };
        let s = Sinfo::parse(
            "common\t影\ndress\t服\tdiff\t基本\t服\ndress\t水着\tdiff\t基本\t水着\t別\nface\t笑@服\t表情/笑a\teye==2\nface\t笑@服\t表情/笑b\teye0\nface\t笑@水着\t笑a\naddgroup\t影\nadd\t影\t影\n",
        )
        .unwrap();
        let on = |v: Vec<bool>| v.iter().enumerate().filter(|x| *x.1).map(|x| p.layers[x.0].id).filter(|id| *id < 8).collect::<Vec<_>>();
        assert_eq!(on(s.shown(&p, "服", "基本", "笑").unwrap()), [1, 4, 6]);
        assert_eq!(on(s.shown(&p, "水着", "基本", "笑").unwrap()), [3, 5, 6]);
        assert_eq!(on(s.shown(&p, "服", "基本", "").unwrap()), [4, 6]);
        assert!(s.shown(&p, "服", "无", "").is_err() && s.shown(&p, "无", "基本", "").is_err() && s.shown(&p, "服", "基本", "无").is_err());
        // 图里没有的图层什么也不显示（引擎就这样），带 `$` 条件的报错。
        let none = Sinfo::parse("dress\t服\tdiff\t基本\t無い\n").unwrap();
        assert_eq!(on(none.shown(&p, "服", "基本", "").unwrap()), Vec::<i64>::new());
        assert!(Sinfo::parse("dress\t服\tdiff\t基本\t服$f.x\n").unwrap().shown(&p, "服", "基本", "").is_err());
        // 只写名字的先找组。
        let names = Names::new(&p);
        assert_eq!((names.find("表情/笑a"), names.find("笑a"), names.find("表情")), (Some(0), Some(2), Some(7)));
        // 空条件字符串不得下溢 panic。
        let mut vars = std::collections::BTreeMap::new();
        assert_eq!(lay_cond(&mut vars, ""), "");
    }
}
