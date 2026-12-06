//! KAG 宏参数与标签表达式拼出的名字。
//!
//! 宏（`[macro name=X]` … `[endmacro]`）里的标签参数可以写成 TJS 式子：
//! - 字串拼接：`&"quest_"+mp.page`、`&"profile_main"+(mp.title?"_title":"")`
//! - 模板字串：`&@"${mp.rolltype}_rollflag"`、`&@"quest_${mp.page}"`
//! - 格式化：`&"*%s_common".sprintf(mp.page)`
//! - 宏间转交与缺省值：宏 A 调用宏 B 时用 `%p`、`%p|default`、`*` 或字面值传递参数。
//!
//! 引擎调用宏时把调用处的参数放进 `mp` 再求值（KAGParser 宏展开 + `KAGWindow` 对 `&` 参数执行 `Scripts.eval`）。
//! 这里对所有可静态展开的组合（含三元分支两边）建立模板，并沿宏调用链复合（最多 4 层），再把各处调用写死的实参代进去，
//! 产出候选名（哈希匹配才认）。同时对普通 KAG 标签里的常量表达式（如三元分支两边都是字面值）直接展开为候选。
//!
//! 常见模式包括 `@screen storage='&"quest_"+mp.page'`、`@"..."`、`sprintf`、三元表达式与多层宏透传。

use std::collections::{BTreeSet, HashMap};

use crate::ks::{Item, items};

/// 表达式展开时的最大分支数，防止多重三元组合爆炸。
const MAX_BRANCHES: usize = 16;

/// 宏间调用链复合的最大层数。
const MAX_CHAIN_DEPTH: usize = 4;

/// 复合后的模板总数上限。
const MAX_TEMPLATES: usize = 4096;

/// 式子的一段：字面值，或一个宏参数（可选缺省值）。
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
enum Part {
    Text(String),
    Param(String, Option<String>),
}

/// 一个宏里一个能求出来的式子。
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Template {
    /// 宏名（小写：KAGParser 的标签名不分大小写）。
    pub name: String,
    parts: Vec<Part>,
}

/// 宏定义体内部对另一个宏（标签）的调用，用于跨文件多级宏复合。
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct CallLink {
    caller: String,
    callee: String,
    star: bool,
    args: Vec<(String, String)>,
}

/// 存进字串缓存的分隔符。
const SEP: char = '\u{1f}';
const PARAM: char = '\u{1e}';
const DEF: char = '\u{1d}';
const LINK: char = '\u{1c}';

impl Template {
    pub fn encode(&self) -> String {
        let mut s = self.name.clone();
        for p in &self.parts {
            s.push(SEP);
            match p {
                Part::Text(t) => s.push_str(t),
                Part::Param(n, def) => {
                    s.push(PARAM);
                    s.push_str(n);
                    if let Some(d) = def {
                        s.push(DEF);
                        s.push_str(d);
                    }
                }
            }
        }
        s
    }

    pub fn decode(s: &str) -> Option<Self> {
        if s.starts_with(LINK) {
            return None;
        }
        let mut it = s.split(SEP);
        let name = it.next()?.to_owned();
        if name.is_empty() {
            return None;
        }
        let parts = it
            .map(|p| match p.strip_prefix(PARAM) {
                Some(rest) => match rest.split_once(DEF) {
                    Some((n, d)) => Part::Param(n.to_owned(), Some(d.to_owned())),
                    None => Part::Param(rest.to_owned(), None),
                },
                None => Part::Text(p.to_owned()),
            })
            .collect();
        Some(Self { name, parts })
    }

    /// 代入一处调用的参数；用到的参数在调用处写死（不是 `&` 式子、不是 `%` 转交的）或有缺省值才求得出。
    fn apply(&self, args: &HashMap<String, String>) -> Option<String> {
        let mut out = String::new();
        for p in &self.parts {
            match p {
                Part::Text(t) => out.push_str(t),
                Part::Param(n, def) => {
                    let v = match args.get(n) {
                        Some(v) => {
                            if v.starts_with(['&', '%']) {
                                return None;
                            }
                            v.as_str()
                        }
                        None => def.as_deref()?,
                    };
                    out.push_str(v);
                }
            }
        }
        Some(out)
    }
}

impl CallLink {
    fn encode(&self) -> String {
        let mut s = String::new();
        s.push(LINK);
        s.push_str(&self.caller);
        s.push(SEP);
        s.push_str(&self.callee);
        s.push(SEP);
        s.push(if self.star { '1' } else { '0' });
        for (k, v) in &self.args {
            s.push(SEP);
            s.push_str(k);
            s.push(DEF);
            s.push_str(v);
        }
        s
    }

    fn decode(s: &str) -> Option<Self> {
        let rest = s.strip_prefix(LINK)?;
        let mut it = rest.split(SEP);
        let caller = it.next()?.to_owned();
        let callee = it.next()?.to_owned();
        let star = it.next()? == "1";
        let mut args = Vec::new();
        for pair in it {
            if let Some((k, v)) = pair.split_once(DEF) {
                args.push((k.to_owned(), v.to_owned()));
            }
        }
        Some(Self { caller, callee, star, args })
    }
}

/// 去掉最外层成对括号（仅当首 `(` 与末 `)` 配对时）。
fn strip_parens(mut s: &str) -> &str {
    loop {
        s = s.trim();
        let Some(inner) = s.strip_prefix('(').and_then(|r| r.strip_suffix(')')) else {
            return s;
        };
        let (mut depth, mut quote, mut paired) = (0i32, None, true);
        let mut chars = inner.chars();
        while let Some(c) = chars.next() {
            match quote {
                Some(_) if c == '\\' => _ = chars.next(),
                Some(q) if c == q => quote = None,
                Some(_) => {}
                None if matches!(c, '"' | '\'') => quote = Some(c),
                None if c == '(' => depth += 1,
                None if c == ')' => {
                    depth -= 1;
                    if depth < 0 {
                        paired = false;
                        break;
                    }
                }
                None => {}
            }
        }
        if paired && depth == 0 {
            s = inner;
        } else {
            return s;
        }
    }
}

/// TJS 的字串字面值（`"…"`、`'…'`）。转义只认 `\\`、`\"`、`\'`，别的（`\n`、`\x`……）不是文件名，不求。
fn literal(s: &str) -> Option<String> {
    let q = s.chars().next().filter(|c| matches!(c, '"' | '\''))?;
    let body = s.get(1..s.len().checked_sub(1)?)?;
    if !s.ends_with(q) || s.len() < 2 {
        return None;
    }
    let mut out = String::new();
    let mut chars = body.chars();
    while let Some(c) = chars.next() {
        match c {
            '\\' => match chars.next()? {
                e @ ('\\' | '"' | '\'') => out.push(e),
                _ => return None,
            },
            c if c == q => return None,
            c => out.push(c),
        }
    }
    Some(out)
}

/// `mp.参数`、`mp["参数"]`、`mp['参数']`。
fn param(s: &str) -> Option<String> {
    let rest = s.strip_prefix("mp")?.trim_start();
    if let Some(n) = rest.strip_prefix('.') {
        let n = n.trim();
        return (!n.is_empty() && n.chars().all(|c| c.is_alphanumeric() || c == '_')).then(|| n.to_lowercase());
    }
    let inner = rest.strip_prefix('[')?.strip_suffix(']')?.trim();
    literal(inner).map(|n| n.to_lowercase())
}

/// 按顶层分隔符切开（忽略引号、`(...)`、`[...]`、`{...}` 内）。
fn split_top(expr: &str, delim: char) -> Vec<&str> {
    let (mut out, mut start, mut quote) = (Vec::new(), 0, None);
    let (mut paren, mut bracket, mut brace) = (0i32, 0i32, 0i32);
    let mut chars = expr.char_indices();
    while let Some((i, c)) = chars.next() {
        match quote {
            Some(_) if c == '\\' => _ = chars.next(),
            Some(q) if c == q => quote = None,
            Some(_) => {}
            None if matches!(c, '"' | '\'') => quote = Some(c),
            None if c == '(' => paren += 1,
            None if c == ')' => paren = (paren - 1).max(0),
            None if c == '[' => bracket += 1,
            None if c == ']' => bracket = (bracket - 1).max(0),
            None if c == '{' => brace += 1,
            None if c == '}' => brace = (brace - 1).max(0),
            None if c == delim && paren == 0 && bracket == 0 && brace == 0 => {
                out.push(expr.get(start..i).unwrap_or_default().trim());
                start = i + c.len_utf8();
            }
            None => {}
        }
    }
    out.push(expr.get(start..).unwrap_or_default().trim());
    out
}

/// 顶层三元运算符 `cond ? then_expr : else_expr`；返回 `(then_expr, else_expr)`。
fn split_ternary(expr: &str) -> Option<(&str, &str)> {
    let (mut quote, mut paren, mut bracket, mut brace) = (None, 0i32, 0i32, 0i32);
    let (mut q_pos, mut nested_q) = (None, 0i32);
    let mut chars = expr.char_indices();
    while let Some((i, c)) = chars.next() {
        match quote {
            Some(_) if c == '\\' => _ = chars.next(),
            Some(q) if c == q => quote = None,
            Some(_) => {}
            None if matches!(c, '"' | '\'') => quote = Some(c),
            None if c == '(' => paren += 1,
            None if c == ')' => paren = (paren - 1).max(0),
            None if c == '[' => bracket += 1,
            None if c == ']' => bracket = (bracket - 1).max(0),
            None if c == '{' => brace += 1,
            None if c == '}' => brace = (brace - 1).max(0),
            None if paren == 0 && bracket == 0 && brace == 0 => {
                if c == '?' {
                    if q_pos.is_none() {
                        q_pos = Some(i);
                    } else {
                        nested_q += 1;
                    }
                } else if c == ':'
                    && let Some(qp) = q_pos
                {
                    if nested_q == 0 {
                        let then_s = expr.get(qp + 1..i)?.trim();
                        let else_s = expr.get(i + 1..)?.trim();
                        return Some((then_s, else_s));
                    }
                    nested_q -= 1;
                }
            }
            None => {}
        }
    }
    None
}

/// 合并连续的 `Part::Text`。
fn normalize_parts(parts: Vec<Part>) -> Vec<Part> {
    let mut out: Vec<Part> = Vec::with_capacity(parts.len());
    for p in parts {
        match (out.last_mut(), p) {
            (Some(Part::Text(a)), Part::Text(b)) => a.push_str(&b),
            (_, Part::Text(t)) if t.is_empty() => {}
            (_, p) => out.push(p),
        }
    }
    if out.is_empty() {
        out.push(Part::Text(String::new()));
    }
    out
}

/// 多段分支做笛卡尔积（限制最多 [`MAX_BRANCHES`] 路）。
fn cartesian(groups: Vec<Vec<Vec<Part>>>) -> Vec<Vec<Part>> {
    let mut acc: Vec<Vec<Part>> = vec![Vec::new()];
    for group in groups {
        if group.is_empty() {
            return Vec::new();
        }
        let mut next = Vec::new();
        for a in &acc {
            for g in &group {
                let mut combined = a.clone();
                combined.extend(g.iter().cloned());
                next.push(normalize_parts(combined));
                if next.len() >= MAX_BRANCHES {
                    return next;
                }
            }
        }
        acc = next;
    }
    acc
}

/// 解析 TJS 模板字串 `@"prefix${expr}suffix"` / `@'...'`。
fn parse_template_literal(s: &str, depth: usize) -> Option<Vec<Vec<Part>>> {
    let rest = s.strip_prefix('@')?;
    let q = rest.chars().next().filter(|c| matches!(c, '"' | '\''))?;
    if !rest.ends_with(q) || rest.len() < 2 {
        return None;
    }
    let body = rest.get(1..rest.len() - 1)?;
    let mut groups: Vec<Vec<Vec<Part>>> = Vec::new();
    let mut text = String::new();
    let bytes = body.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let ch = body.get(i..)?.chars().next()?;
        if ch == '\\' {
            i += 1;
            let esc = body.get(i..)?.chars().next()?;
            match esc {
                e @ ('\\' | '"' | '\'' | '$') => {
                    text.push(e);
                    i += e.len_utf8();
                }
                _ => return None,
            }
            continue;
        }
        if ch == q {
            return None;
        }
        if ch == '$' && bytes.get(i + 1) == Some(&b'{') {
            if !text.is_empty() {
                groups.push(vec![vec![Part::Text(std::mem::take(&mut text))]]);
            }
            let start = i + 2;
            let mut j = start;
            let mut brace = 1i32;
            let mut inner_q = None;
            while j < bytes.len() && brace > 0 {
                let c = body.get(j..)?.chars().next()?;
                match inner_q {
                    Some(_) if c == '\\' => {
                        j += 1;
                        if let Some(n) = body.get(j..).and_then(|r| r.chars().next()) {
                            j += n.len_utf8();
                        }
                        continue;
                    }
                    Some(iq) if c == iq => inner_q = None,
                    Some(_) => {}
                    None if matches!(c, '"' | '\'') => inner_q = Some(c),
                    None if c == '{' => brace += 1,
                    None if c == '}' => brace -= 1,
                    None => {}
                }
                j += c.len_utf8();
            }
            if brace != 0 {
                return None;
            }
            let inner = body.get(start..j - 1)?;
            let parsed = parse_expr(inner, depth + 1);
            if parsed.is_empty() {
                return None;
            }
            groups.push(parsed);
            i = j;
            continue;
        }
        text.push(ch);
        i += ch.len_utf8();
    }
    if !text.is_empty() || groups.is_empty() {
        groups.push(vec![vec![Part::Text(text)]]);
    }
    Some(cartesian(groups))
}

/// 解析 `"fmt".sprintf(arg1, arg2, ...)`。
fn parse_sprintf(s: &str, depth: usize) -> Option<Vec<Vec<Part>>> {
    let body = s.strip_suffix(')')?;
    let (lhs, rhs) = body.split_once(".sprintf(")?;
    let fmt = literal(lhs.trim())?;
    let raw_args = if rhs.trim().is_empty() { Vec::new() } else { split_top(rhs, ',') };
    // 解析格式串中的字面段和占位符（只认简单 `%s`、`%d`、`%0Nd`、`%x`、`%0Nx`、`%u`，`%%` 为字面 `%`）。
    #[derive(Clone, Copy)]
    enum Spec {
        Str,
        Int(usize, bool), // (宽度, 是否十六进制)
    }
    let mut chunks: Vec<String> = Vec::new();
    let mut specs: Vec<Spec> = Vec::new();
    let mut cur = String::new();
    let mut chars = fmt.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '%' {
            cur.push(c);
            continue;
        }
        if chars.peek() == Some(&'%') {
            chars.next();
            cur.push('%');
            continue;
        }
        let mut width = 0usize;
        let mut zero_pad = false;
        if chars.peek() == Some(&'0') {
            zero_pad = true;
            chars.next();
        }
        while let Some(&d) = chars.peek().filter(|d| d.is_ascii_digit()) {
            width = width.saturating_mul(10).saturating_add((d as u8 - b'0') as usize);
            chars.next();
        }
        let spec = match chars.next()? {
            's' => Spec::Str,
            'd' | 'i' | 'u' => Spec::Int(if zero_pad { width } else { 0 }, false),
            'x' | 'X' => Spec::Int(if zero_pad { width } else { 0 }, true),
            _ => return None,
        };
        chunks.push(std::mem::take(&mut cur));
        specs.push(spec);
    }
    chunks.push(cur);
    if specs.len() != raw_args.len() || specs.is_empty() {
        return None;
    }
    let mut groups: Vec<Vec<Vec<Part>>> = Vec::new();
    for (idx, (chunk, spec)) in chunks.iter().zip(&specs).enumerate() {
        if !chunk.is_empty() {
            groups.push(vec![vec![Part::Text(chunk.clone())]]);
        }
        let arg_s = raw_args.get(idx)?.trim();
        let parsed = if let Ok(v) = arg_s.parse::<i64>() {
            let formatted = match spec {
                Spec::Int(w, false) if *w > 0 => format!("{v:0w$}"),
                Spec::Int(w, true) if *w > 0 => format!("{v:0w$x}"),
                Spec::Int(_, true) => format!("{v:x}"),
                _ => v.to_string(),
            };
            vec![vec![Part::Text(formatted)]]
        } else {
            let p = parse_expr(arg_s, depth + 1);
            if p.is_empty() {
                return None;
            }
            p
        };
        groups.push(parsed);
    }
    if let Some(last) = chunks.last().filter(|s| !s.is_empty()) {
        groups.push(vec![vec![Part::Text(last.clone())]]);
    }
    Some(cartesian(groups))
}

/// 解析一个 TJS 表达式，返回所有静态可求的分支（每条分支是一串 `Part`）。
fn parse_expr(raw: &str, depth: usize) -> Vec<Vec<Part>> {
    if depth > 8 {
        return Vec::new();
    }
    let s = strip_parens(raw);
    if s.is_empty() {
        return Vec::new();
    }
    // 1. 顶层三元：两边分支都展开。
    if let Some((a, b)) = split_ternary(s) {
        let mut out = parse_expr(a, depth + 1);
        for branch in parse_expr(b, depth + 1) {
            if out.len() < MAX_BRANCHES && !out.contains(&branch) {
                out.push(branch);
            }
        }
        return out;
    }
    // 2. 顶层 `+` 拼接。
    let plus = split_top(s, '+');
    if plus.len() > 1 {
        let mut groups = Vec::with_capacity(plus.len());
        for t in plus {
            let parsed = parse_expr(t, depth + 1);
            if parsed.is_empty() {
                return Vec::new();
            }
            groups.push(parsed);
        }
        return cartesian(groups);
    }
    // 3. 原子项：字面值、模板字串、`.sprintf(...)`、`mp.参数`、纯整数（供 `+` 拼接）。
    if let Some(t) = literal(s) {
        return vec![vec![Part::Text(t)]];
    }
    if let Some(t) = parse_template_literal(s, depth) {
        return t;
    }
    if let Some(t) = parse_sprintf(s, depth) {
        return t;
    }
    if let Some(p) = param(s) {
        return vec![vec![Part::Param(p, None)]];
    }
    if !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()) {
        return vec![vec![Part::Text(s.to_owned())]];
    }
    Vec::new()
}

/// 一个 `&` 参数的式子：返回（需要宏参数的模板, 不含参数的常量展开）。
fn parse_tag_expr(macro_name: &str, value: &str) -> (Vec<Template>, Vec<String>) {
    let Some(expr) = value.strip_prefix('&') else {
        return (Vec::new(), Vec::new());
    };
    let branches = parse_expr(expr, 0);
    let mut templates = Vec::new();
    let mut consts = Vec::new();
    let name = macro_name.to_lowercase();
    for parts in branches {
        let has_text = parts.iter().any(|p| matches!(p, Part::Text(t) if !t.is_empty()));
        let has_param = parts.iter().any(|p| matches!(p, Part::Param(..)));
        if has_param && has_text {
            templates.push(Template { name: name.clone(), parts });
        } else if !has_param && has_text {
            let s: String = parts.into_iter().filter_map(|p| if let Part::Text(t) = p { Some(t) } else { None }).collect();
            if s.len() >= 2 && s != expr.trim().trim_matches(['"', '\'']) {
                consts.push(s);
            }
        }
    }
    (templates, consts)
}

/// 解析 KAG `%param` / `%param|default`。
fn parse_forward(v: &str) -> Option<(String, Option<String>)> {
    let rest = v.strip_prefix('%')?;
    let (name, def) = match rest.split_once('|') {
        Some((n, d)) => (n.trim(), Some(d.to_owned())),
        None => (rest.trim(), None),
    };
    (!name.is_empty() && name.chars().all(|c| c.is_alphanumeric() || c == '_')).then(|| (name.to_lowercase(), def))
}

/// 忽略明显不会再被定义成带拼接参数的宏的 KAG 内建流程/文字标签，控制缓存体积。
fn skip_callee(name: &str) -> bool {
    matches!(
        name,
        "macro" | "endmacro" | "if" | "elsif" | "else" | "endif" | "eval" | "iscript" | "endscript" | "r" | "l" | "p" | "cm" | "ct" | "er" | "s" | "return"
    )
}

/// 从一份 KAG 剧本抽取：`(写入字串缓存的宏模板与调用链编码, 可直接作候选的常量展开)`。
pub fn extract(text: &str) -> (Vec<String>, Vec<String>) {
    let mut entries: Vec<String> = Vec::new();
    let mut consts: Vec<String> = Vec::new();
    let mut inside: Option<String> = None;
    for (_, item) in items(text) {
        let Item::Tag { name, args } = item else { continue };
        if name.eq_ignore_ascii_case("macro") {
            inside = args.iter().find(|(k, _)| k.eq_ignore_ascii_case("name")).map(|(_, v)| v.to_lowercase());
            continue;
        }
        if name.eq_ignore_ascii_case("endmacro") {
            inside = None;
            continue;
        }
        if let Some(m) = &inside {
            for (_, v) in &args {
                let (ts, cs) = parse_tag_expr(m, v);
                entries.extend(ts.into_iter().map(|t| t.encode()));
                consts.extend(cs);
            }
            let callee = name.to_lowercase();
            if !skip_callee(&callee) && callee != *m {
                let star = args.iter().any(|(k, _)| *k == "*");
                let mapped: Vec<(String, String)> =
                    args.iter().filter(|(k, v)| *k != "*" && !v.is_empty() && v.len() <= 128).map(|(k, v)| (k.to_lowercase(), (*v).to_owned())).collect();
                if star || mapped.iter().any(|(_, v)| v.starts_with('%') || !v.starts_with('&')) {
                    entries.push(CallLink { caller: m.clone(), callee, star, args: mapped }.encode());
                }
            }
        } else {
            // 普通 KAG 标签中的 `&` 常量表达式（如三元分支两边均为字面值、模板/sprintf 常量）。
            for (_, v) in &args {
                let (_, cs) = parse_tag_expr("", v);
                consts.extend(cs);
            }
        }
    }
    entries.sort();
    entries.dedup();
    consts.sort();
    consts.dedup();
    (entries, consts)
}

/// 跨文件汇总全部宏模板与宏间调用链，做多级宏复合（最多 [`MAX_CHAIN_DEPTH`] 层），
/// 返回 `(全部可展开模板, 复合中已完全定值的常量候选)`。
pub fn resolve(raw: &[String]) -> (Vec<Template>, Vec<String>) {
    let mut templates: Vec<Template> = Vec::new();
    let mut links: Vec<CallLink> = Vec::new();
    for s in raw {
        if let Some(l) = CallLink::decode(s) {
            links.push(l);
        } else if let Some(t) = Template::decode(s) {
            templates.push(t);
        }
    }
    templates.sort();
    templates.dedup();
    links.sort();
    links.dedup();
    let mut consts = BTreeSet::new();
    if links.is_empty() || templates.is_empty() {
        return (templates, Vec::new());
    }
    let mut seen: BTreeSet<Template> = templates.iter().cloned().collect();
    for _ in 0..MAX_CHAIN_DEPTH {
        let mut by_callee: HashMap<&str, Vec<&Template>> = HashMap::new();
        for t in &templates {
            by_callee.entry(t.name.as_str()).or_default().push(t);
        }
        let mut added = Vec::new();
        for link in &links {
            let Some(ts) = by_callee.get(link.callee.as_str()) else { continue };
            let arg_map: HashMap<&str, &str> = link.args.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
            for t in ts {
                let mut groups: Vec<Vec<Vec<Part>>> = Vec::new();
                let mut ok = true;
                for part in &t.parts {
                    match part {
                        Part::Text(txt) => groups.push(vec![vec![Part::Text(txt.clone())]]),
                        Part::Param(p, def) => match arg_map.get(p.as_str()).copied() {
                            Some(raw_v) if raw_v.starts_with('%') => {
                                if let Some((fwd, fwd_def)) = parse_forward(raw_v) {
                                    groups.push(vec![vec![Part::Param(fwd, fwd_def.or_else(|| def.clone()))]]);
                                } else {
                                    ok = false;
                                    break;
                                }
                            }
                            Some(raw_v) if raw_v.starts_with('&') => {
                                let parsed = parse_expr(&raw_v[1..], 0);
                                if parsed.is_empty() {
                                    ok = false;
                                    break;
                                }
                                groups.push(parsed);
                            }
                            Some(lit) => groups.push(vec![vec![Part::Text(lit.to_owned())]]),
                            None if link.star => groups.push(vec![vec![Part::Param(p.clone(), def.clone())]]),
                            None => match def {
                                Some(d) => groups.push(vec![vec![Part::Text(d.clone())]]),
                                None => {
                                    ok = false;
                                    break;
                                }
                            },
                        },
                    }
                }
                if !ok {
                    continue;
                }
                for parts in cartesian(groups) {
                    let has_param = parts.iter().any(|p| matches!(p, Part::Param(..)));
                    let has_text = parts.iter().any(|p| matches!(p, Part::Text(t) if !t.is_empty()));
                    if !has_param {
                        let s: String = parts.into_iter().filter_map(|p| if let Part::Text(t) = p { Some(t) } else { None }).collect();
                        if !s.is_empty() {
                            consts.insert(s);
                        }
                    } else if has_text {
                        let nt = Template { name: link.caller.clone(), parts };
                        if seen.len() + added.len() < MAX_TEMPLATES && !seen.contains(&nt) {
                            added.push(nt);
                        }
                    }
                }
            }
        }
        if added.is_empty() {
            break;
        }
        for t in added {
            if seen.insert(t.clone()) {
                templates.push(t);
            }
        }
    }
    templates.sort();
    templates.dedup();
    (templates, consts.into_iter().collect())
}

/// 一份剧本里对这些宏的调用，代进式子得到的字串。
pub fn expand(text: &str, list: &[Template]) -> BTreeSet<String> {
    let mut by_name: HashMap<&str, Vec<&Template>> = HashMap::new();
    for t in list {
        by_name.entry(t.name.as_str()).or_default().push(t);
    }
    let mut out = BTreeSet::new();
    for (_, item) in items(text) {
        let Item::Tag { name, args } = item else { continue };
        let Some(ts) = by_name.get(name.to_lowercase().as_str()) else { continue };
        let args: HashMap<String, String> = args.iter().map(|(k, v)| (k.to_lowercase(), (*v).to_owned())).collect();
        out.extend(ts.iter().filter_map(|t| t.apply(&args)));
    }
    out
}

/// 剧本里写着这个宏的调用（字串缓存里的词：`@名字`，或者 `[名字` 切开后的 `名字`）。
pub fn mentions(strings: &[String], list: &[Template]) -> bool {
    list.iter().any(|t| strings.iter().any(|s| s.strip_prefix('@').unwrap_or(s).eq_ignore_ascii_case(&t.name)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn macro_parameters() {
        let ks = "[macro name=\"screen_main2\"]\n@screen page=%page storage='&\"quest_\"+mp.page' rclick_main\n\
                  @main page=%page target='&mp.target+\"_1\"' cond=\"&f(mp.point)>1\"\n@x a='&\"a\\\\b\"+mp[\"Q\"]'\n[endmacro]\n\
                  @screen page=x storage='&\"no_\"+mp.page'\n";
        let (raw, _) = extract(ks);
        let (t, _) = resolve(&raw);
        assert_eq!(t.len(), 3, "{t:?}");
        assert_eq!(Template::decode(&t[0].encode()).as_ref(), Some(&t[0]));
        let calls =
            "@screen_main2 page=main2_001 target=*goto\n[SCREEN_MAIN2 page=\"mam2_021\"]\n@screen_main2 page=%page\n@screen_main2 page='&x'\n@other page=z\n";
        let got: Vec<String> = expand(calls, &t).into_iter().collect();
        assert_eq!(got, ["*goto_1", "quest_main2_001", "quest_mam2_021"]);
        assert!(expand("@screen_main2 q=1 page=p", &t).contains("a\\b1"));
        // 写不出值的式子、只有参数的式子不要模板。
        for v in ["&mp.page", "&\"a\"", "&\"a\"+f(mp.page)", "&\"a\\n\"+mp.page", "&'a'+mp.", "&\"a\"+mp.b c"] {
            assert!(parse_tag_expr("m", v).0.is_empty(), "{v}");
        }
        assert!(mentions(&["@screen_main2".to_owned()], &t) && mentions(&["Screen_Main2".to_owned()], &t) && !mentions(&["screen".to_owned()], &t));
    }

    /// 模板字串 `@"..."`、`.sprintf(...)`、三元分支、`%param|default` 与多层宏链。
    #[test]
    fn macro_templates_sprintf_ternary_and_chains() {
        let ks = r#"
[macro name="inner"]
@img storage='&@"ev_${mp.id}"'
@sub target='&"*%s_common".sprintf(mp.page)'
@alt storage='&"profile_"+(mp.title?"title":"main")'
@opt storage='&"bg_"+(mp.alt?mp.alt:"def")'
[endmacro]
[macro name="outer"]
@inner id=%who|001 page=%p
[endmacro]
[macro name="wrap"]
@outer *
[endmacro]
@image storage='&"stage_"+(f.night?"night":"day")'
"#;
        let (raw, consts) = extract(ks);
        assert!(
            consts.contains(&"profile_title".to_owned()) && consts.contains(&"profile_main".to_owned()) && consts.contains(&"bg_def".to_owned()),
            "{consts:?}"
        );
        assert!(consts.contains(&"stage_night".to_owned()) && consts.contains(&"stage_day".to_owned()), "{consts:?}");
        let (t, _) = resolve(&raw);
        let calls = "@wrap who=007 p=scn1\n@wrap p=scn2\n@inner id=010 page=p0 alt=alt1\n";
        let got = expand(calls, &t);
        for want in ["ev_007", "ev_001", "*scn1_common", "*scn2_common", "ev_010", "*p0_common", "bg_alt1"] {
            assert!(got.contains(want), "missing {want} in {got:?}");
        }
    }
}
