//! 脚本的可编辑文本（反汇编）与编回（汇编）。
//!
//! ```text
//! .version 555
//! .encoding cp932
//!
//! LABEL es.SND                        ; 这里是 ysl.ybn 里的标签
//!     3  GOSUB #:s="es.SND", PINT:i=21, PSTR2:s="voice001"
//!     4  WORD| 「こんにちは」
//!     4  RETURNCODE codes=[1 0]
//!     9  IF cond:i=@1000 == 5, else=L12, end=L15
//! ```
//!
//! - 行首的数是源文件行号；指令名、形参名来自 `ysc.ybn`（没有名字的命令写 `op42`，没有名字的形参写 `#0`、`#1`）。
//! - 形参后面是值类型：`i` 整数、`f` 浮点、`s` 字符串、`r` 字符串引用、`t` 没写类型，其余写数字；`+=` 之类是赋值运算。
//! - `WORD`（台词）写成 `WORD| 文本`，文本一直到行尾；其余有数据的参数都是表达式。
//! - `IF` / `ELSE` / `LOOP` 的跳转目标写成标号 `L数字`；标号在目标指令前单独一行。
//! - `RETURNCODE codes=[…]` 是没有数据的参数表，从 `from` 起依次编号。
//!
//! 数据段按参数顺序首尾相接，跳转参数的偏移是目标指令处的数据长度——编译器就是这么排的，所以不写偏移；
//! 个别不合规律的写成 `@@偏移`。反汇编时就编回来核对，编不回原样的报错。

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt::Write as _;

use anyhow::{Context, Result, bail, ensure};
use vnab_core::encoding::{self, Codepage};

use crate::chars;
use crate::expr;
use crate::io::{hex, unhex};
use crate::script::{Arg, Inst, Script};
use crate::tables::{Command, Commands};

/// 赋值运算的写法（LET 等参数头里的第 4 个字节）。
const OPERS: [&str; 9] = ["=", "+=", "-=", "*=", "/=", "%=", "&=", "|=", "^="];

/// 有跳转参数的命令。
const CONTROL: [&str; 4] = ["IF", "ELSE", "IFBLEND", "LOOP"];

fn type_name(ty: u8) -> String {
    match ty {
        0 => "t".to_owned(),
        1 => "i".to_owned(),
        2 => "f".to_owned(),
        3 => "s".to_owned(),
        4 => "r".to_owned(),
        n => n.to_string(),
    }
}

fn parse_type(s: &str) -> Result<u8> {
    Ok(match s {
        "t" => 0,
        "i" => 1,
        "f" => 2,
        "s" => 3,
        "r" => 4,
        n => n.parse().with_context(|| trf!("值类型 {n} 不对", "bad value type {n}"))?,
    })
}

/// 反汇编用到的上下文：命令表、这个脚本里的标签（指令序号 → 名字）。
#[derive(Debug, Clone)]
pub struct Env<'a> {
    pub commands: &'a Commands,
    pub labels: Vec<(u32, String)>,
    /// 源文件名，写在开头的注释里。
    pub source: String,
    /// 指令序号 → 写在行尾的注释（资源在哪）。
    pub notes: HashMap<usize, String>,
}

impl<'a> Env<'a> {
    pub fn new(commands: &'a Commands) -> Self {
        Self { commands, labels: Vec::new(), source: String::new(), notes: HashMap::new() }
    }
}

/// 一个参数的写法。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Shape {
    /// 数据在数据段里。
    Data,
    /// 跳转目标（长度字段 = 指令序号）。
    Jump,
    /// 没有数据的代码（长度字段就是值）。
    Code,
}

/// 每条指令开始时数据段已经有多长，和每个参数的写法（反汇编、汇编用同一套规则）。
struct Plan {
    shapes: Vec<Shape>,
    /// 每条指令之前的数据长度（最后多一项是总长）。
    before: Vec<u32>,
}

/// 一个参数是哪种：`RETURNCODE` 的都是代码，流程命令后面没有类型的是跳转，其余的数据在数据段里。
fn shape(name: &str, n: usize, a: &Arg) -> Shape {
    if name == "RETURNCODE" {
        Shape::Code
    } else if n > 0 && a.ty == 0 && CONTROL.contains(&name) {
        Shape::Jump
    } else {
        Shape::Data
    }
}

/// 命令 `name` 的第 `n` 个参数是不是跳转目标。
pub fn is_jump(name: &str, n: usize, a: &Arg) -> bool {
    shape(name, n, a) == Shape::Jump
}

/// 命令 `name` 的第 `n` 个参数在数据段里有没有数据。
pub fn has_data(name: &str, n: usize, a: &Arg) -> bool {
    shape(name, n, a) == Shape::Data
}

/// O(1) 操作码与形参名预计算查找表（避免逐条指令扫描命令表与形参表）。
struct OpLookup<'a> {
    cmds: [Option<&'a Command>; 256],
    cmd_names: Vec<String>,
    param_names: Vec<Vec<String>>,
    control: [bool; 256],
}

impl<'a> OpLookup<'a> {
    fn new(commands: &'a Commands) -> Self {
        let mut cmds: [Option<&'a Command>; 256] = [None; 256];
        let mut first_op: HashMap<&'a str, u8> = HashMap::with_capacity(commands.list.len().min(256));
        for (i, c) in commands.list.iter().enumerate().take(256) {
            cmds[i] = Some(c);
            first_op.entry(c.name.as_str()).or_insert(i as u8);
        }
        let mut cmd_names = Vec::with_capacity(256);
        let mut param_names = Vec::with_capacity(256);
        let mut control = [false; 256];
        for op in 0..=255u8 {
            let cmd = cmds[usize::from(op)];
            let name = cmd.map(|c| c.name.as_str()).filter(|n| {
                first_op.get(n) == Some(&op)
                    && !n.is_empty()
                    && n.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.'))
                    && !n.starts_with("op")
                    && *n != "LABEL"
            });
            cmd_names.push(name.map_or_else(|| format!("op{op}"), str::to_owned));
            control[usize::from(op)] = cmd.is_some_and(|c| CONTROL.contains(&c.name.as_str()));
            let mut pnames = Vec::new();
            if let Some(c) = cmd {
                let mut counts: HashMap<&str, usize> = HashMap::with_capacity(c.params.len());
                for p in &c.params {
                    *counts.entry(p.name.as_str()).or_insert(0) += 1;
                }
                pnames.reserve(c.params.len().min(256));
                for (id, p) in c.params.iter().enumerate().take(256) {
                    let plain = !p.name.is_empty()
                        && p.name.chars().all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '_' | '.'))
                        && !p.name.starts_with(|ch: char| ch.is_ascii_digit());
                    let unique = counts.get(p.name.as_str()) == Some(&1);
                    // 这几个词在文本里另有用途。
                    let reserved = matches!(p.name.as_str(), "else" | "end" | "jump" | "codes" | "from" | "cond");
                    pnames.push(if plain && unique && !reserved { p.name.clone() } else { format!("#{id}") });
                }
            }
            param_names.push(pnames);
        }
        Self { cmds, cmd_names, param_names, control }
    }

    fn raw_name(&self, op: u8) -> Option<&'a str> {
        self.cmds[usize::from(op)].map(|c| c.name.as_str())
    }

    fn command_name(&self, op: u8) -> &str {
        self.cmd_names.get(usize::from(op)).map_or("", String::as_str)
    }

    fn is_control(&self, op: u8) -> bool {
        self.control[usize::from(op)]
    }

    fn param_name(&self, op: u8, id: u16) -> Cow<'_, str> {
        if let Ok(idx) = u8::try_from(id)
            && let Some(s) = self.param_names.get(usize::from(op)).and_then(|v| v.get(usize::from(idx)))
        {
            return Cow::Borrowed(s.as_str());
        }
        Cow::Owned(format!("#{id}"))
    }
}

fn plan(s: &Script, lookup: &OpLookup<'_>) -> Plan {
    let mut shapes = Vec::with_capacity(s.args.len());
    let mut before = Vec::with_capacity(s.insts.len() + 1);
    let mut end = 0u32;
    for (_, i, _, args) in s.each() {
        before.push(end);
        let name = lookup.raw_name(i.op).unwrap_or_default();
        for (n, a) in args.iter().enumerate() {
            let shape = shape(name, n, a);
            shapes.push(shape);
            if shape == Shape::Data && a.off == end {
                end = end.saturating_add(a.len);
            }
        }
    }
    before.push(end);
    Plan { shapes, before }
}

/// 原始文本写成一行。
fn raw_text(b: &[u8], cp: Codepage) -> String {
    expr::one_line(&encoding::decode(b, cp))
}

fn join_rows(rows: &[Row], insts: usize) -> String {
    let mut o = String::with_capacity(insts * 48);
    for r in rows {
        o.push_str(&r.text);
        o.push('\n');
    }
    o
}

/// 脚本 → 文本；编不回原样的报错。
pub fn disassemble(s: &Script, cp: Codepage, cx: &Env<'_>) -> Result<String> {
    let rows = listing_inner(s, cp, cx, true);
    let o = join_rows(&rows, s.insts.len());
    let back = assemble(&o, cx.commands)?;
    ensure!(
        back.script == *s,
        "{}",
        tr!("脚本的文本形式编不回原样，不支持这个脚本的布局", "the text form of this script does not assemble back identically; its layout is not supported")
    );
    Ok(o)
}

/// 脚本 → 逐行文本（同 [`disassemble`] 核对无损往返，但直接返回行列表避免调用方重复反汇编）。
pub(crate) fn disassemble_rows(s: &Script, cp: Codepage, cx: &Env<'_>) -> Result<Vec<Row>> {
    let rows = listing_inner(s, cp, cx, true);
    let o = join_rows(&rows, s.insts.len());
    let back = assemble(&o, cx.commands)?;
    ensure!(
        back.script == *s,
        "{}",
        tr!("脚本的文本形式编不回原样，不支持这个脚本的布局", "the text form of this script does not assemble back identically; its layout is not supported")
    );
    Ok(rows)
}

/// 脚本 → 只读文本（跳过表达式与整脚本的往返汇编核对，供预览与全局搜索使用）。
pub fn disassemble_fast(s: &Script, cp: Codepage, cx: &Env<'_>) -> String {
    let rows = listing_inner(s, cp, cx, false);
    join_rows(&rows, s.insts.len())
}

/// 反汇编的一行：是第几条指令的（标签、说明行是 None）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Row {
    pub inst: Option<usize>,
    pub text: String,
}

/// 逐行的反汇编。
pub fn listing(s: &Script, cp: Codepage, cx: &Env<'_>) -> Vec<Row> {
    listing_inner(s, cp, cx, true)
}

fn listing_inner(s: &Script, cp: Codepage, cx: &Env<'_>, verify: bool) -> Vec<Row> {
    let lookup = OpLookup::new(cx.commands);
    let p = plan(s, &lookup);
    let mut targets: BTreeSet<u32> = BTreeSet::new();
    for (a, shape) in s.args.iter().zip(&p.shapes) {
        if *shape == Shape::Jump && (a.len as usize) <= s.insts.len() && a.len != 0 {
            targets.insert(a.len);
        }
    }
    let mut labels: BTreeMap<u32, Vec<&str>> = BTreeMap::new();
    cx.labels.iter().for_each(|(i, n)| labels.entry(*i).or_default().push(n));

    let mut o: Vec<Row> = Vec::with_capacity(s.insts.len() + 16);
    let plain = |o: &mut Vec<Row>, text: String| o.push(Row { inst: None, text });
    if !cx.source.is_empty() {
        plain(&mut o, format!(";! {}", cx.source));
    }
    plain(&mut o, format!(".version {}", s.version));
    plain(&mut o, format!(".encoding {}", cp.name()));
    if s.reserved != 0 {
        plain(&mut o, format!(".reserved {}", s.reserved));
    }
    plain(&mut o, String::new());
    let mark = |o: &mut Vec<Row>, i: usize| {
        let i = i as u32;
        for n in labels.get(&i).into_iter().flatten() {
            plain(o, format!("LABEL {}", expr::one_line(n)));
        }
        if targets.contains(&i) {
            plain(o, format!("L{i}:"));
        }
    };
    let show = |v: &[u8]| if verify { expr::to_text(v, cp) } else { expr::to_text_fast(v, cp) };
    for (i, inst, first, args) in s.each() {
        mark(&mut o, i);
        let line = s.lines.get(i).copied().unwrap_or(0);
        let raw_op = lookup.raw_name(inst.op);
        let base_name = lookup.command_name(inst.op);
        let name: Cow<'_, str> = if inst.flags != 0 { Cow::Owned(format!("{base_name}.{}", inst.flags)) } else { Cow::Borrowed(base_name) };
        let shapes = p.shapes.get(first..first + args.len()).unwrap_or_default();
        let mut end = p.before.get(i).copied().unwrap_or(0);
        // 台词：只有一个原始文本参数。
        if let ([a], [Shape::Data], Some("WORD")) = (args, shapes, raw_op)
            && a.ty == 0
            && a.oper == 0
            && a.id == 0
            && a.off == end
            && let Some(v) = s.value(a)
        {
            let t = raw_text(v, cp);
            if !verify || encoding::encode(&t, cp).is_ok_and(|b| b == v) {
                o.push(Row { inst: Some(i), text: format!("{line:>5}  {name}| {t}") });
                continue;
            }
        }
        // LET：目标 运算 值。
        if let [d, v] = args
            && raw_op == Some("LET")
            && shapes == [Shape::Data; 2]
            && (d.id, v.id, v.oper) == (0, 0, 0)
            && usize::from(d.oper) < OPERS.len()
            && d.off == end
            && v.off == end + d.len
            && let (Some(x), Some(y)) = (s.value(d), s.value(v))
        {
            let op = OPERS.get(usize::from(d.oper)).unwrap_or(&"=");
            let text = format!("{line:>5}  {name} {}:{} {op} {}:{}", type_name(d.ty), show(x), type_name(v.ty), show(y));
            o.push(Row { inst: Some(i), text });
            continue;
        }
        let mut parts: Vec<String> = Vec::new();
        let mut n = 0;
        let control = lookup.is_control(inst.op);
        let is_word = raw_op == Some("WORD");
        let jumps = shapes.iter().filter(|x| **x == Shape::Jump).count();
        while let (Some(a), Some(shape)) = (args.get(n), shapes.get(n)) {
            match shape {
                Shape::Jump => {
                    let seen = shapes.get(..n).unwrap_or_default().iter().filter(|x| **x == Shape::Jump).count();
                    let word = match (jumps, seen) {
                        (2, 0) => "else",
                        (2, 1) | (1, 0) => "end",
                        _ => "jump",
                    };
                    let usual = if a.len == 0 { 0 } else { p.before.get(a.len as usize).copied().unwrap_or(u32::MAX) };
                    let target = if a.len == 0 { "none".to_owned() } else { format!("L{}", a.len) };
                    let mut t = format!("{word}={target}");
                    if a.off != usual {
                        let _ = write!(t, "@@{}", a.off);
                    }
                    if a.id != 0 || a.oper != 0 {
                        let _ = write!(t, "~{}/{}", a.id, a.oper);
                    }
                    parts.push(t);
                    n += 1;
                }
                Shape::Code => {
                    // 连续编号的一串：仅当全部参数 ty == 0 && oper == 0 && off == 0 时才用 codes=[...] 简写。
                    let mut m = n;
                    while args
                        .get(m)
                        .zip(shapes.get(m))
                        .is_some_and(|(x, sh)| *sh == Shape::Code && x.ty == 0 && x.oper == 0 && x.off == 0 && usize::from(x.id) == usize::from(a.id) + (m - n))
                    {
                        m += 1;
                    }
                    if m == n {
                        // 有非零 ty / oper / off 的按完整参数写出，避免 codes=[...] 丢失字段。
                        let label = lookup.param_name(inst.op, a.id);
                        let oper = OPERS.get(usize::from(a.oper)).map_or_else(|| format!("~{}=", a.oper), |x| (*x).to_owned());
                        parts.push(format!("{label}:{}{oper}none{{{}}}@@{}", type_name(a.ty), a.len, a.off));
                        n += 1;
                        continue;
                    }
                    let list: Vec<String> = args.get(n..m).unwrap_or_default().iter().map(|x| x.len.to_string()).collect();
                    let from = if a.id == 0 { String::new() } else { format!("from={} ", a.id) };
                    parts.push(format!("{from}codes=[{}]", list.join(" ")));
                    n = m;
                }
                Shape::Data => {
                    let label = if control && n == 0 && a.id == 0 { Cow::Borrowed("cond") } else { lookup.param_name(inst.op, a.id) };
                    let oper = OPERS.get(usize::from(a.oper)).map_or_else(|| format!("~{}=", a.oper), |x| (*x).to_owned());
                    let mut t = format!("{label}:{}{oper}", type_name(a.ty));
                    match s.value(a) {
                        Some(v) if is_word => {
                            let x = raw_text(v, cp);
                            if !x.contains('`') && (!verify || encoding::encode(&x, cp).is_ok_and(|b| b == v)) {
                                let _ = write!(t, "`{x}`");
                            } else {
                                let _ = write!(t, "raw{{{}}}", hex(v));
                            }
                        }
                        Some(v) => t.push_str(&show(v)),
                        None => {
                            let _ = write!(t, "none{{{}}}", a.len);
                        }
                    }
                    if a.off != end {
                        let _ = write!(t, "@@{}", a.off);
                    } else {
                        end = end.saturating_add(a.len);
                    }
                    parts.push(t);
                    n += 1;
                }
            }
        }
        let note = cx.notes.get(&i).map_or_else(String::new, |n| format!("  ; {}", expr::one_line(n)));
        let text = format!("{line:>5}  {name}{}{}{note}", if parts.is_empty() { "" } else { " " }, parts.join(", "));
        o.push(Row { inst: Some(i), text });
    }
    mark(&mut o, s.insts.len());
    o
}

/// 编回的结果。
#[derive(Debug, Clone)]
pub struct Assembled {
    pub script: Script,
    pub encoding: Codepage,
    /// 文本里的标签（名字, 指令序号），用来更新 ysl.ybn。
    pub labels: Vec<(String, u32)>,
}

/// 指令名 → 编号（命令表里第一个同名的；`op数字` 直接是编号）。
fn op_of(names: &HashMap<&str, u8>, name: &str) -> Result<u8> {
    if let Some(v) = names.get(name) {
        return Ok(*v);
    }
    let op = name.strip_prefix("op").and_then(|n| n.parse().ok());
    op.with_context(|| trf!("没有叫 {name} 的指令", "no command named {name}"))
}

/// 台词行（`行号  名字| 文本`）：`|` 之前的和文本；不是台词行的是 None。
pub fn text_line(line: &str) -> Option<(&str, &str)> {
    let t = line.trim_start();
    let t = t.trim_start_matches(|c: char| c.is_ascii_digit());
    let digits = line.trim_start().len() - t.len();
    let name = t.trim_start();
    let n = name.find(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '_' | '.'))).unwrap_or(name.len());
    let rest = name.get(n..)?;
    (digits > 0 && n > 0 && rest.starts_with('|')).then(|| {
        let at = line.len() - rest.len();
        let body = rest.get(1..).unwrap_or_default();
        (line.get(..at).unwrap_or_default(), body.strip_prefix(' ').unwrap_or(body))
    })
}

/// 文本开头 `.encoding` 写的编码；没写报错。
pub fn encoding_of(text: &str) -> Result<Codepage> {
    let v = text.lines().find_map(|l| l.trim().strip_prefix(".encoding "));
    Codepage::parse(v.context(tr!("文本里没有 .encoding 行，请重新导出", "the text has no .encoding line; export it again"))?.trim())
}

/// 把一段文字的字节从一种编码换成另一种；有解不出、写不出的字就报错。
pub fn recode_bytes(b: &[u8], from: Codepage, to: Codepage) -> Result<Vec<u8>> {
    if b.is_ascii() {
        return Ok(b.to_vec());
    }
    let text = encoding::recode(&encoding::decode(b, from), from, to)
        .with_context(|| trf!("不是 {} 的字节（用 --read / --encoding 指定读取编码）", "bytes that are not {} (give the read encoding)", from.name()))?;
    ensure!(
        !chars::undecodable(&text),
        "{}",
        trf!(
            "“{text}” 里有不是 {} 的字节（用 --read / --encoding 指定读取编码）",
            "\"{text}\" has bytes that are not {} (give the read encoding)",
            from.name()
        )
    );
    encoding::encode(&text, to)
}

/// 换编码：正文（`WORD`）都换，表达式里的字符串由 `text(参数序号, 第几个字符串)` 说了算，其余的字节不动。
pub fn recode(s: &Script, commands: &Commands, from: Codepage, to: Codepage, text: &dyn Fn(usize, usize) -> bool) -> Result<Script> {
    if from == to {
        return Ok(s.clone());
    }
    rewrite(s, commands, |k, name, old| {
        if name == "WORD" {
            return recode_bytes(old, from, to);
        }
        expr::map_strings(old, |m, inner| if text(k, m) { recode_bytes(inner, from, to) } else { Ok(inner.to_vec()) })
    })
}

/// 换掉参数的数据：`new(参数序号, 命令, 原来的)`。数据段照原来的排法重排，偏移跟着调。
pub fn rewrite(s: &Script, commands: &Commands, new: impl Fn(usize, &str, &[u8]) -> Result<Vec<u8>>) -> Result<Script> {
    // 各段数据：(起点, 长度) → 新内容。
    let mut parts: BTreeMap<(u32, u32), Vec<u8>> = BTreeMap::new();
    for (n, i, first, args) in s.each() {
        let name = commands.name(i.op).unwrap_or_default();
        for (k, a) in args.iter().enumerate().filter(|(k, a)| has_data(name, *k, a) && a.len > 0) {
            let at = || trf!("第 {n} 条指令（{name}）", "instruction {n} ({name})");
            let old = s.value(a).context(tr!("参数的数据越界", "argument data out of range")).with_context(at)?;
            let new = new(first + k, name, old).with_context(at)?;
            let slot = parts.entry((a.off, a.len)).or_insert_with(|| new.clone());
            ensure!(*slot == new, "{}", trf!("{}：同一段数据有两种用法，换不了", "{}: the same data is used in two ways and cannot be changed", at()));
        }
    }
    // 旧偏移 → 新偏移：段的边界、段之间的空隙。
    let mut data = Vec::with_capacity(s.data.len());
    let mut moved: BTreeMap<u32, u32> = BTreeMap::new();
    let mut at = 0u32;
    for ((off, len), new) in &parts {
        ensure!(*off >= at, "{}", tr!("数据段里有重叠的数据，换不了", "overlapping data cannot be changed"));
        let gap = s.data.get(at as usize..*off as usize).context(tr!("参数的数据越界", "argument data out of range"))?;
        data.extend_from_slice(gap);
        moved.insert(*off, u32::try_from(data.len())?);
        data.extend(new);
        at = off + len;
        moved.insert(at, u32::try_from(data.len())?);
    }
    data.extend_from_slice(s.data.get(at as usize..).unwrap_or_default());
    let place = |off: u32| -> Result<u32> {
        let (old, new) = moved.range(..=off).next_back().map_or((0, 0), |(a, b)| (*a, *b));
        let inside = parts.range(..=(off, u32::MAX)).next_back().is_some_and(|((o, l), _)| off > *o && off < o + l);
        ensure!(!inside, "{}", trf!("偏移 {off} 指到了一段数据中间，换不了", "offset {off} points inside other data and cannot be changed"));
        Ok(new + (off - old))
    };
    let mut out = s.clone();
    out.data = data;
    let mut k = 0;
    for (_, i, _, args) in s.each() {
        let name = commands.name(i.op).unwrap_or_default();
        for (n, a) in args.iter().enumerate() {
            let slot = out.args.get_mut(k).context(tr!("参数序号越界", "argument index out of range"))?;
            k += 1;
            match shape(name, n, a) {
                Shape::Code => {}
                Shape::Jump => slot.off = place(a.off)?,
                Shape::Data => {
                    slot.off = place(a.off)?;
                    if let Some(new) = parts.get(&(a.off, a.len)) {
                        slot.len = u32::try_from(new.len())?;
                    }
                }
            }
        }
    }
    Ok(out)
}

/// 文本 → 脚本，编码照文本里 `.encoding` 写的。
pub fn assemble(text: &str, commands: &Commands) -> Result<Assembled> {
    let mut names: HashMap<&str, u8> = HashMap::new();
    for (i, x) in commands.list.iter().enumerate() {
        if let Ok(i) = u8::try_from(i) {
            names.entry(x.name.as_str()).or_insert(i);
        }
    }
    let mut version = None;
    let mut a = Assembler {
        commands,
        script: Script { version: 0, reserved: 0, insts: Vec::new(), args: Vec::new(), data: Vec::new(), lines: Vec::new() },
        cp: encoding_of(text)?,
        jumps: Vec::new(),
        before: Vec::new(),
        placed: Vec::new(),
    };
    let mut local: HashMap<&str, u32> = HashMap::new();
    let mut labels = Vec::new();
    // 字符表的变量：`<…>` 按它展开。
    let mut chars: Option<u16> = None;
    for (n, line) in text.lines().enumerate() {
        let at = || trf!("第 {} 行：{line}", "line {}: {line}", n + 1);
        let t = line.trim_start();
        if t.is_empty() || t.starts_with(';') {
            continue;
        }
        if let Some(d) = t.strip_prefix('.') {
            let (key, value) = d.split_once(' ').unwrap_or((d, ""));
            let value = value.trim();
            match key {
                "version" => version = Some(value.parse().with_context(at)?),
                "reserved" => a.script.reserved = value.parse().with_context(at)?,
                "encoding" => {}
                "chars" => chars = Some(value.strip_prefix('$').and_then(|v| v.parse().ok()).with_context(at)?),
                _ => bail!("{}", at()),
            }
            continue;
        }
        if let Some(name) = t.strip_prefix("LABEL ") {
            labels.push((name.trim_end().to_owned(), a.script.insts.len() as u32));
            continue;
        }
        if let Some(l) = t.trim_end().strip_suffix(':').filter(|l| l.strip_prefix('L').is_some_and(|d| !d.is_empty() && d.chars().all(|c| c.is_ascii_digit())))
        {
            ensure!(local.insert(l, a.script.insts.len() as u32).is_none(), "{}", trf!("标号 {l} 重复：{}", "duplicate label {l}: {}", at()));
            continue;
        }
        match chars.filter(|_| chars::is_code(t)) {
            Some(v) => a.line(&chars::unfold(t, v).with_context(at)?, &names),
            None => a.line(t, &names),
        }
        .with_context(at)?;
    }
    a.script.version = version.context(tr!("文本里没有 .version 行，请重新导出", "the text has no .version line; export it again"))?;
    a.before.push(u32::try_from(a.script.data.len())?);
    for (off, v) in std::mem::take(&mut a.placed) {
        let end = off + v.len();
        if a.script.data.len() < end {
            a.script.data.resize(end, 0);
        }
        a.script.data.get_mut(off..end).context(tr!("指定的偏移太大", "explicit offset too large"))?.copy_from_slice(&v);
    }
    for (arg, name, off) in std::mem::take(&mut a.jumps) {
        let target = *local.get(name.as_str()).with_context(|| trf!("没有标号 {name}", "no label {name}"))?;
        let usual = if target == 0 { 0 } else { *a.before.get(target as usize).context(tr!("标号越界", "label out of range"))? };
        let slot = a.script.args.get_mut(arg).context(tr!("参数序号越界", "argument index out of range"))?;
        slot.len = target;
        slot.off = off.unwrap_or(usual);
    }
    Ok(Assembled { script: a.script, encoding: a.cp, labels })
}

struct Assembler<'a> {
    commands: &'a Commands,
    script: Script,
    cp: Codepage,
    /// 等标号的参数：(参数序号, 标号, 写明的偏移)。
    jumps: Vec<(usize, String, Option<u32>)>,
    before: Vec<u32>,
    /// 指定了偏移的数据。
    placed: Vec<(usize, Vec<u8>)>,
}

/// 名字部分（字母、数字、`_`、`.`、`#`）。
fn word(s: &str) -> (&str, &str) {
    let n = s.find(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '#' | '/'))).unwrap_or(s.len());
    s.split_at(n)
}

impl Assembler<'_> {
    fn end(&self) -> Result<u32> {
        Ok(u32::try_from(self.script.data.len())?)
    }

    /// `@@偏移`（没有就是 None）和剩下的文本。
    fn explicit(s: &str) -> Result<(Option<u32>, &str)> {
        let Some(r) = s.strip_prefix("@@") else { return Ok((None, s)) };
        let n = r.find(|c: char| !c.is_ascii_digit()).unwrap_or(r.len());
        let (d, rest) = r.split_at(n);
        Ok((Some(d.parse().with_context(|| trf!("偏移不对：{s}", "bad offset: {s}"))?), rest))
    }

    /// 放一个有数据的参数。
    fn data(&mut self, id: u16, ty: u8, oper: u8, v: &[u8], off: Option<u32>) -> Result<()> {
        let len = u32::try_from(v.len())?;
        let end = self.end()?;
        let off = match off {
            Some(off) => {
                // 指定了偏移：和别的参数共用，或者在那一处另放（可能在后面），等全部排完再填。
                self.placed.push((off as usize, v.to_vec()));
                off
            }
            None => {
                self.script.data.extend(v);
                end
            }
        };
        self.script.args.push(Arg { id, ty, oper, len, off });
        Ok(())
    }

    fn line(&mut self, t: &str, names: &HashMap<&str, u8>) -> Result<()> {
        let n = t.find(|c: char| !c.is_ascii_digit()).unwrap_or(t.len());
        let line: u32 = t.get(..n).unwrap_or_default().parse().context(tr!("行首要有源文件行号", "a source line number is expected first"))?;
        let t = t.get(n..).unwrap_or_default().trim_start();
        let (full, rest) = word(t);
        let (name, flags) = match full.rsplit_once('.') {
            Some((n, f)) if !f.is_empty() && f.chars().all(|c| c.is_ascii_digit()) && !names.contains_key(full) => {
                (n, f.parse().context(tr!("标志不对", "bad flags"))?)
            }
            _ => (full, 0u16),
        };
        let op = op_of(names, name)?;
        let first = self.script.args.len();
        self.before.push(self.end()?);
        if let Some(text) = rest.strip_prefix('|') {
            let text = text.strip_prefix(' ').unwrap_or(text);
            let v = encoding::encode(text, self.cp)?;
            self.data(0, 0, 0, &v, None)?;
        } else if name == "LET" && self.is_let_shorthand(op, rest.trim_start()) {
            self.assignment(rest.trim_start())?;
        } else {
            self.arguments(op, rest)?;
        }
        let argc = u8::try_from(self.script.args.len() - first).ok().context(tr!("一条指令最多 255 个参数", "at most 255 arguments per command"))?;
        self.script.insts.push(Inst { op, argc, flags });
        self.script.lines.push(line);
        Ok(())
    }

    /// `LET` 简写判定：冒号前是合法值类型（含多位数类型），且不是 `形参名:类型=表达式` 形式。
    fn is_let_shorthand(&self, op: u8, s: &str) -> bool {
        let Some((lhs, rhs)) = s.split_once(':') else { return false };
        if parse_type(lhs).is_err() {
            return false;
        }
        let has_param = self.commands.list.get(usize::from(op)).is_some_and(|c| c.params.iter().any(|p| !p.name.is_empty() && p.name == lhs));
        if has_param {
            let n = rhs.find(|c: char| !c.is_ascii_alphanumeric()).unwrap_or(rhs.len());
            let (ty, after) = rhs.split_at(n);
            if parse_type(ty).is_ok() && (after.starts_with('~') || OPERS.iter().any(|o| after.starts_with(o))) {
                return false;
            }
        }
        true
    }

    /// `i:@1000 += i:5`。
    fn assignment(&mut self, s: &str) -> Result<()> {
        let (ty, rest) = s.split_once(':').context("LET")?;
        let (dest, n) = expr::read(rest, self.cp)?;
        let rest = rest.get(n..).unwrap_or_default().trim_start();
        // 两个字符的先比（`==` 不会出现在这里：目标后面一定是赋值）。
        let oper = OPERS.iter().enumerate().skip(1).find(|(_, o)| rest.starts_with(**o)).map_or(0, |(i, _)| i);
        let op = OPERS.get(oper).copied().unwrap_or("=");
        let rest = rest.strip_prefix(op).with_context(|| trf!("LET 缺少 =：{rest}", "LET needs =: {rest}"))?.trim_start();
        let (vt, value) = rest.split_once(':').with_context(|| trf!("LET 的值缺少类型：{rest}", "the LET value has no type: {rest}"))?;
        let v = expr::from_text(value, self.cp)?;
        self.data(0, parse_type(ty)?, u8::try_from(oper)?, &dest, None)?;
        self.data(0, parse_type(vt)?, 0, &v, None)
    }

    fn arguments(&mut self, op: u8, s: &str) -> Result<()> {
        let mut s = s.trim();
        while !s.is_empty() && !s.starts_with(';') {
            let (label, rest) = word(s);
            s = match label {
                "else" | "end" | "jump" if rest.starts_with('=') => self.jump(rest.get(1..).unwrap_or_default())?,
                "from" | "codes" if rest.starts_with('=') => self.codes(s)?,
                _ => self.value(op, label, rest)?,
            };
            s = s.trim_start();
            match s.strip_prefix(',') {
                Some(r) => s = r.trim_start(),
                None => ensure!(s.is_empty() || s.starts_with(';'), "{}", trf!("多余的内容：{s}", "unexpected text: {s}")),
            }
        }
        Ok(())
    }

    fn jump<'s>(&mut self, s: &'s str) -> Result<&'s str> {
        let (target, rest) = word(s);
        let (off, rest) = Self::explicit(rest)?;
        let (mut id, mut oper) = (0, 0);
        let mut rest = rest;
        if let Some(r) = rest.strip_prefix('~') {
            let (w, r) = word(r);
            let (a, b) = w.split_once('/').context(tr!("跳转参数不对", "bad jump argument"))?;
            (id, oper) = (a.parse()?, b.parse()?);
            rest = r;
        }
        if target != "none" {
            self.jumps.push((self.script.args.len(), target.to_owned(), off));
        }
        self.script.args.push(Arg { id, ty: 0, oper, len: 0, off: off.unwrap_or(0) });
        Ok(rest)
    }

    fn codes<'s>(&mut self, s: &'s str) -> Result<&'s str> {
        let mut from = 0u16;
        let mut s = s;
        if let Some(r) = s.strip_prefix("from=") {
            let (w, r) = word(r);
            from = w.parse().context("from")?;
            s = r.trim_start();
        }
        let r = s.strip_prefix("codes=[").with_context(|| trf!("缺少 codes=[：{s}", "codes=[ expected: {s}"))?;
        let (list, rest) = r.split_once(']').context(tr!("缺少 ]", "] expected"))?;
        for (i, v) in list.split_whitespace().enumerate() {
            let id = u16::try_from(i).ok().and_then(|i| from.checked_add(i)).context(tr!("编号太大", "index too large"))?;
            self.script.args.push(Arg { id, ty: 0, oper: 0, len: v.parse().with_context(|| v.to_owned())?, off: 0 });
        }
        Ok(rest)
    }

    fn value<'s>(&mut self, op: u8, label: &str, rest: &'s str) -> Result<&'s str> {
        let id: u16 = if label == "cond" {
            0
        } else if let Some(n) = label.strip_prefix('#') {
            if n.is_empty() { self.by_name(op, label)? } else { n.parse().with_context(|| trf!("形参 {label} 不对", "bad parameter {label}"))? }
        } else {
            self.by_name(op, label)?
        };
        let rest = rest.strip_prefix(':').with_context(|| trf!("{label} 之后缺少 :类型", ":type expected after {label}"))?;
        let n = rest.find(|c: char| !c.is_ascii_alphanumeric()).unwrap_or(rest.len());
        let (ty, rest) = rest.split_at(n);
        let ty = parse_type(ty)?;
        let (oper, rest) = match rest.strip_prefix('~') {
            Some(r) => {
                let (n, r) = r.split_once('=').context("~n=")?;
                (n.parse()?, r)
            }
            None => {
                let i = OPERS.iter().enumerate().skip(1).find(|(_, o)| rest.starts_with(**o)).map_or(0, |(i, _)| i);
                let o = OPERS.get(i).copied().unwrap_or("=");
                (u8::try_from(i)?, rest.strip_prefix(o).with_context(|| trf!("{label} 缺少 =", "= expected after {label}"))?)
            }
        };
        if let Some(r) = rest.strip_prefix("none{") {
            let (n, r) = r.split_once('}').context("}")?;
            let (off, r) = Self::explicit(r)?;
            let off = off.unwrap_or(self.end()?);
            self.script.args.push(Arg { id, ty, oper, len: n.parse()?, off });
            return Ok(r);
        }
        let (v, rest) = if rest.starts_with("raw{") || rest.starts_with('`') && self.commands.name(op) == Some("WORD") {
            if let Some(r) = rest.strip_prefix("raw{") {
                let (h, r) = r.split_once('}').context("}")?;
                (unhex(h)?, r)
            } else if let Some(r) = rest.strip_prefix('`') {
                let (t, r) = r.split_once('`').context(tr!("缺少结尾的 `", "closing ` expected"))?;
                (encoding::encode(t, self.cp)?, r)
            } else {
                let (v, n) = expr::read(rest, self.cp)?;
                (v, rest.get(n..).unwrap_or_default())
            }
        } else {
            let (v, n) = expr::read(rest, self.cp)?;
            (v, rest.get(n..).unwrap_or_default())
        };
        let (off, rest) = Self::explicit(rest)?;
        self.data(id, ty, oper, &v, off)?;
        Ok(rest)
    }

    fn by_name(&self, op: u8, name: &str) -> Result<u16> {
        let c = self.commands.list.get(usize::from(op));
        let i = c.and_then(|c| c.params.iter().position(|p| p.name == name));
        Ok(u16::try_from(i.with_context(|| trf!("这条指令没有叫 {name} 的形参", "this command has no parameter named {name}"))?)?)
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use crate::tables;

    const CP: Codepage = Codepage::Cp932;

    pub fn commands() -> Commands {
        Commands { list: tables::tests::commands() }
    }

    pub const TEXT: &str = "; userscript\\a.yst\n.version 555\n.encoding cp932\n\nLABEL es.INIT\n    1  LET i:@1000 += i:5\n    2  LET s:$1001 = s:\"あ\" + str(@1000)\n    3  IF cond:i=@1000 == 5, else=L5, end=L6\n    4  GOSUB.8 #0:s=\"es.SND\", PINT:i=21, PSTR2:s=\"voice\"\n    5  ELSE\nL5:\n    6  WORD| 「こんにちは」,\"x\" ; 注\nL6:\n    7  IFEND\n    8  LOOP #0:i=3, end=L9\n    9  LOOPEND\nL9:\nLABEL ES.TEXT\n   10  RETURNCODE codes=[1 0 0]\n   11  RETURNCODE from=256 codes=[0 1]\n   12  END\n";

    fn env(c: &Commands) -> Env<'_> {
        Env::new(c)
    }

    #[test]
    fn text_round_trips() {
        let c = commands();
        let a = assemble(TEXT, &c).unwrap();
        assert_eq!(a.labels, [("es.INIT".to_owned(), 0), ("ES.TEXT".to_owned(), 9)]);
        assert_eq!(a.script.insts.len(), 12);
        let cx = Env { labels: a.labels.iter().map(|(n, i)| (*i, n.clone())).collect(), source: "userscript\\a.yst".into(), ..env(&c) };
        let text = disassemble(&a.script, CP, &cx).unwrap();
        let b = assemble(&text, &c).unwrap();
        assert_eq!(b.script, a.script, "{text}");
        assert_eq!(disassemble(&b.script, CP, &cx).unwrap(), text);
        assert_eq!(text_line("    6  WORD| a| b=1"), Some(("    6  WORD", "a| b=1")));
        assert!(text_line("    6  GOSUB #0:s=\"a| b\"").is_none() && text_line("LABEL a| b").is_none());
    }

    #[test]
    fn inserting_keeps_jumps_right() {
        let c = commands();
        let a = assemble(TEXT, &c).unwrap();
        let more = assemble(&TEXT.replace("    6  WORD|", "    6  WORD| 增加\n    6  WORD|").replace("cp932", "gbk"), &c).unwrap();
        assert_eq!(more.script.insts.len(), a.script.insts.len() + 1);
        assert_eq!(more.labels[1].1, 10);
        let jumps = |s: &Script| s.args.iter().filter(|x| x.ty == 0 && x.len > 1 && x.len < 12).map(|x| x.len).collect::<Vec<_>>();
        assert_ne!(jumps(&a.script), jumps(&more.script));
        assert_eq!(more.encoding, Codepage::Gbk);
    }

    /// 换编码：正文换，字符串按用途换，跳转的偏移跟着数据走。
    #[test]
    fn recoding_moves_the_data() {
        let c = commands();
        let a = assemble(TEXT, &c).unwrap().script;
        let all = recode(&a, &c, CP, Codepage::Utf8, &|_, _| true).unwrap();
        let t = disassemble(&all, Codepage::Utf8, &env(&c)).unwrap();
        assert!(t.contains("WORD| 「こんにちは」") && t.contains("s:\"あ\" + str") && !t.contains("@@"), "{t}");
        let words = recode(&a, &c, CP, Codepage::Utf8, &|_, _| false).unwrap();
        let t = disassemble(&words, Codepage::Utf8, &env(&c)).unwrap();
        assert!(t.contains("WORD| 「こんにちは」") && t.contains("s:\"{\\x82}{\\xA0}\" + str"), "{t}");
        assert_eq!(recode(&all, &c, Codepage::Utf8, CP, &|_, _| true).unwrap(), a);
        // 写不出的字、解不出的字节都报错。
        assert!(recode(&a, &c, CP, Codepage::Windows1252, &|_, _| true).is_err());
        let mut bad = a.clone();
        let at = bad.data.windows(2).position(|w| w == b"\x82\xb1").unwrap();
        bad.data[at] = 0xFD;
        assert!(recode(&bad, &c, CP, Codepage::Utf8, &|_, _| false).is_err());
    }

    #[test]
    fn oddities_survive() {
        let c = commands();
        let mut s = assemble(TEXT, &c).unwrap().script;
        // 跳转偏移不合规律、共用数据、数据越界、保留字。
        let j = s.args.iter().position(|a| a.ty == 0 && a.len == 5).unwrap();
        s.args[j].off = 7;
        s.reserved = 9;
        let last = s.args.len();
        s.insts.push(Inst { op: 200, argc: 2, flags: 5 });
        s.lines.push(99);
        s.args.push(Arg { id: 3, ty: 1, oper: 12, len: 4, off: s.args[0].off });
        s.args.push(Arg { id: 300, ty: 9, oper: 0, len: 4, off: 1_000_000 });
        assert_eq!(last + 2, s.args.len());
        let text = disassemble(&s, CP, &env(&c)).unwrap();
        assert_eq!(assemble(&text, &c).unwrap().script, s, "{text}");
        // 尾部有谁也没引用的数据：文本写不出来，报错。
        s.data.extend(b"tail");
        assert!(disassemble(&s, CP, &env(&c)).is_err());

        // LET 两位数类型简写、单字符形参名不被误判为简写、RETURNCODE 非零 ty/off 不用 codes=[]。
        let two_digit = ".version 555\n.encoding cp932\n    1  LET 10:@1000 = 10:5\n";
        let td = assemble(two_digit, &c).unwrap();
        assert_eq!((td.script.args[0].ty, td.script.args[1].ty), (10, 10));
        assert_eq!(assemble(&disassemble(&td.script, CP, &env(&c)).unwrap(), &c).unwrap().script, td.script);

        let mut custom = c.clone();
        let let_op = custom.op("LET").unwrap() as usize;
        custom.list[let_op].params = vec![tables::Param { name: "X".into(), kind: 0, rule: 1 }, tables::Param { name: "i".into(), kind: 0, rule: 1 }];
        let named = assemble(".version 555\n.encoding cp932\n    1  LET X:i=@1000, i:i=5\n    2  LET i:i=5\n", &custom).unwrap();
        assert_eq!((named.script.args[0].id, named.script.args[1].id, named.script.args[2].id), (0, 1, 1));

        let mut rc = assemble(".version 555\n.encoding cp932\n    1  RETURNCODE codes=[1 2]\n", &c).unwrap().script;
        rc.args[0].ty = 1;
        rc.args[0].off = 4;
        let rc_text = disassemble(&rc, CP, &env(&c)).unwrap();
        assert!(rc_text.contains("none{1}@@4") && rc_text.contains("from=1 codes=[2]"), "{rc_text}");
        assert_eq!(assemble(&rc_text, &c).unwrap().script, rc);
    }

    #[test]
    fn errors_name_the_line() {
        let c = commands();
        for bad in ["5  NOPE", "GOSUB", "1  IF cond:i=1, else=L7, end=none", "1  GOSUB WHAT:i=1", "1  WORD #0:t=`abc", ".what 1"] {
            let e = assemble(&format!(".version 555\n.encoding cp932\n{bad}\n"), &c);
            assert!(e.is_err(), "{bad}");
        }
        let e = format!("{:#}", assemble(".version 555\n.encoding gbk\n1  WORD| 好\n2  GOSUB Q:i=1", &c).unwrap_err());
        assert!(e.contains('2'), "{e}");
        // 该有的行缺了就报错。
        assert!(assemble(".encoding cp932\n1  END", &c).is_err() && assemble(".version 555\n1  END", &c).is_err());
        assert!(assemble(".version 555\n.encoding cp932\n1  END", &c).is_ok());
    }
}
