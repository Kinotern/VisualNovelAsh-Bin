//! 表达式：后缀记号串 ↔ 可读的中缀写法。
//!
//! 记号 = `u8 种类  u16 长度  数据`（555 版 exe 0x41D14C 逐个执行，处理器表由 0x4683F8 一带填）：
//!
//! | 记号 | 含义 | 文本写法 |
//! |---|---|---|
//! | `B` `W` `I` `L` | 整数（1 / 2 / 4 / 8 字节） | `5`；不是最短的写成 `5:W`，负数 `-5:B` |
//! | `F` | 浮点 | `1.5` |
//! | `M` | 带引号的字符串 | `"…"` |
//! | `H` | 变量 | `@1000` `$1000`（符号 + 编号） |
//! | `V` … `,` … `)` | 数组元素 | `@1000(i, j)` |
//! | `v` | 整个数组 | `@1000()` |
//! | `+ - * / %` `= ! < > S Z` `& \|` `A O ^` | 二元运算 | `+ - * / %` `== != < > <= >=` `& \|` `band bor bxor` |
//! | `R` `s` `i` | 取负、转字符串、转整数 | `-x` `str(x)` `int(x)` |
//!
//! 中缀写法按固定规则编回后缀，编回来和原来一样才用；不一样的写成后缀形式 `rpn[…]`，不是记号串的写成 `hex{…}`，
//! 所以任何内容都能原样读回。

use std::fmt::Write as _;

use anyhow::{Context, Result, bail, ensure};
use vnab_core::encoding::{self, Codepage};

use crate::io::{Reader, hex, unhex};

/// 一个记号。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Token<'a> {
    pub code: u8,
    pub data: &'a [u8],
}

/// 拆成记号；不是正好拆完的返回 None。
pub fn tokens(b: &[u8]) -> Option<Vec<Token<'_>>> {
    let mut r = Reader::new(b);
    let mut out = Vec::new();
    while r.remaining() > 0 {
        let code = r.u8().ok()?;
        let n = r.u16().ok()?;
        out.push(Token { code, data: r.take(usize::from(n)).ok()? });
    }
    Some(out)
}

fn push(out: &mut Vec<u8>, code: u8, data: &[u8]) -> Result<()> {
    out.push(code);
    out.extend(u16::try_from(data.len()).context(tr!("记号太长", "token too long"))?.to_le_bytes());
    out.extend(data);
    Ok(())
}

/// 二元运算：记号、写法、优先级（大的先算）。
const BINARY: [(u8, &str, u8); 16] = [
    (b'|', "|", 1),
    (b'&', "&", 2),
    (b'=', "==", 3),
    (b'!', "!=", 3),
    (b'<', "<", 3),
    (b'>', ">", 3),
    (b'S', "<=", 3),
    (b'Z', ">=", 3),
    (b'O', "bor", 4),
    (b'^', "bxor", 5),
    (b'A', "band", 6),
    (b'+', "+", 7),
    (b'-', "-", 7),
    (b'*', "*", 8),
    (b'/', "/", 8),
    (b'%', "%", 8),
];
const UNARY: u8 = 9;

fn binary(code: u8) -> Option<(&'static str, u8)> {
    BINARY.iter().find(|b| b.0 == code).map(|b| (b.1, b.2))
}

/// 整数记号的值。
pub fn integer(t: &Token<'_>) -> Option<i64> {
    let d = t.data;
    Some(match (t.code, d.len()) {
        (b'B', 1) => i64::from(*d.first()? as i8),
        (b'W', 2) => i64::from(i16::from_le_bytes(d.try_into().ok()?)),
        (b'I', 4) => i64::from(i32::from_le_bytes(d.try_into().ok()?)),
        (b'L', 8) => i64::from_le_bytes(d.try_into().ok()?),
        _ => return None,
    })
}

/// 放得下 `v` 的最短整数记号。
fn shortest(v: i64) -> u8 {
    if i8::try_from(v).is_ok() {
        b'B'
    } else if i16::try_from(v).is_ok() {
        b'W'
    } else if i32::try_from(v).is_ok() {
        b'I'
    } else {
        b'L'
    }
}

fn push_int(out: &mut Vec<u8>, code: u8, v: i64) -> Result<()> {
    let bad = || trf!("{v} 放不进 {} 记号", "{v} does not fit a {} token", char::from(code));
    match code {
        b'B' => push(out, code, &i8::try_from(v).ok().with_context(bad)?.to_le_bytes()),
        b'W' => push(out, code, &i16::try_from(v).ok().with_context(bad)?.to_le_bytes()),
        b'I' => push(out, code, &i32::try_from(v).ok().with_context(bad)?.to_le_bytes()),
        _ => push(out, code, &v.to_le_bytes()),
    }
}

/// 字符串里不能直接写在一行里的字符换成 `{\xHH}`（编码时还原）。
pub fn one_line(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        if (c as u32) < 0x20 || c as u32 == 0x7F {
            let _ = write!(out, "{{\\x{:02X}}}", c as u32);
        } else {
            out.push(c);
        }
    }
    out
}

/// 字符串记号（含引号）的文本；引号不成对、中间又有引号的不能这样写。
fn quoted(d: &[u8], cp: Codepage) -> Option<String> {
    let s = one_line(&encoding::decode(d, cp));
    let mut it = s.chars();
    let q = it.next().filter(|c| matches!(c, '"' | '\''))?;
    let body = it.as_str().strip_suffix(q)?;
    (!body.contains(q)).then_some(s)
}

/// 双字节字符的前导字节：引擎的表（555 版 0x59B4C0，455、462、554 版同）是 cp932 的。译成别的编码的游戏 exe 也跟着改了表，按那种编码算。
fn char_len(d: &[u8], at: usize, cp: Codepage) -> usize {
    match (cp, d.get(at)) {
        (Codepage::Cp932, Some(0x81..=0x9F | 0xE0..=0xFC)) => 2,
        (Codepage::Cp932, _) => 1,
        _ => encoding::char_len(cp, d, at).max(1),
    }
}

/// 字符串常量的内容：照引擎的 `M` 处理器（0x41D338）去引号、还原 `\\` `\n` `\t`；不认识的转义引擎也是只丢掉反斜杠。
pub fn string_bytes(d: &[u8], cp: Codepage) -> Option<Vec<u8>> {
    let (&q, rest) = d.split_first()?;
    let mut out = Vec::with_capacity(rest.len());
    let mut i = 0;
    while let Some(&b) = rest.get(i) {
        if b == q {
            return (i + 1 == rest.len()).then_some(out);
        }
        if b == b'\\' {
            match rest.get(i + 1) {
                Some(b'\\') => out.push(b'\\'),
                Some(b'n') => out.push(b'\n'),
                Some(b't') => out.push(b'\t'),
                _ => {
                    i += 1;
                    continue;
                }
            }
            i += 2;
        } else {
            let n = char_len(rest, i, cp);
            out.extend(rest.get(i..i + n)?);
            i += n;
        }
    }
    None
}

/// 字符串记号的引号里的原字节；不是成对引号的是 None。
fn inner(d: &[u8]) -> Option<&[u8]> {
    match d {
        [q, body @ .., e] if q == e && matches!(q, b'"' | b'\'') => Some(body),
        _ => None,
    }
}

/// 表达式里的字符串逐个处理（第几个、引号里的原字节）→ 新的字节；别的记号不动。
pub fn map_strings(b: &[u8], mut f: impl FnMut(usize, &[u8]) -> Result<Vec<u8>>) -> Result<Vec<u8>> {
    let Some(ts) = tokens(b) else { return Ok(b.to_vec()) };
    let mut out = Vec::with_capacity(b.len());
    let mut m = 0;
    for t in ts {
        match (t.code, inner(t.data)) {
            (b'M', Some(body)) => {
                let q = t.data.first().copied().unwrap_or(b'"');
                let new = f(m, body)?;
                ensure!(!new.contains(&q), "{}", tr!("字符串里不能有括它的引号", "the string must not contain its own quote"));
                let mut d = vec![q];
                d.extend(new);
                d.push(q);
                push(&mut out, b'M', &d)?;
                m += 1;
            }
            _ => push(&mut out, t.code, t.data)?,
        }
    }
    Ok(out)
}

/// 表达式里的字符串（引号里的原字节），按出现的顺序；不是记号串的没有。
pub fn strings(b: &[u8]) -> Vec<&[u8]> {
    tokens(b).unwrap_or_default().iter().filter(|t| t.code == b'M').filter_map(|t| inner(t.data)).collect()
}

/// 常量字符串（整个表达式就是一个 `M`）的内容。
pub fn constant(b: &[u8], cp: Codepage) -> Option<Vec<u8>> {
    match tokens(b)?.as_slice() {
        [t] if t.code == b'M' => string_bytes(t.data, cp),
        _ => None,
    }
}

/// 常量整数（一个整数记号，可以再取负）。
pub fn constant_int(b: &[u8]) -> Option<i64> {
    match tokens(b)?.as_slice() {
        [t] => integer(t),
        [t, r] if r.code == b'R' => integer(t).and_then(i64::checked_neg),
        _ => None,
    }
}

fn variable(d: &[u8]) -> Option<String> {
    let [sigil, lo, hi] = d else { return None };
    let sigil = char::from(*sigil);
    matches!(sigil, '@' | '$' | '#' | '`').then(|| format!("{sigil}{}", u16::from_le_bytes([*lo, *hi])))
}

fn float(d: &[u8]) -> Option<String> {
    let v = f64::from_le_bytes(d.try_into().ok()?);
    // `-0.0`、NaN、负数走后缀写法（负号在中缀里是运算）。
    (v.is_finite() && v.is_sign_positive()).then(|| format!("{v:?}"))
}

/// 字面量和变量的写法（中缀、后缀共用）。
fn atom(t: &Token<'_>, cp: Codepage) -> Option<String> {
    Some(match t.code {
        b'B' | b'W' | b'I' | b'L' => {
            let v = integer(t)?;
            if v >= 0 && shortest(v) == t.code { v.to_string() } else { format!("{v}:{}", char::from(t.code)) }
        }
        b'F' => float(t.data)?,
        b'M' => quoted(t.data, cp)?,
        b'H' => variable(t.data)?,
        b'v' => format!("{}()", variable(t.data)?),
        _ => return None,
    })
}

/// 记号串 → 中缀；结构不对的返回 None。
fn infix(ts: &[Token<'_>], cp: Codepage) -> Option<String> {
    struct Open {
        name: String,
        base: usize,
        args: Vec<String>,
    }
    let mut stack: Vec<(String, u8)> = Vec::new();
    let mut open: Vec<Open> = Vec::new();
    for t in ts {
        match t.code {
            b'V' => open.push(Open { name: variable(t.data)?, base: stack.len(), args: Vec::new() }),
            b',' if t.data.is_empty() => {
                let o = open.last_mut()?;
                (stack.len() == o.base + 1).then_some(())?;
                o.args.push(stack.pop()?.0);
            }
            b')' => {
                let mut o = open.pop()?;
                (stack.len() == o.base + 1).then_some(())?;
                o.args.push(stack.pop()?.0);
                let mut s = format!("{}({})", o.name, o.args.join(", "));

                let [n] = t.data else { return None };
                if *n != 0 {
                    let _ = write!(s, ":{n}");
                }
                stack.push((s, u8::MAX));
            }
            b'R' if t.data.is_empty() => {
                let (x, p) = stack.pop()?;
                let x = if p < UNARY || x.starts_with('-') { format!("({x})") } else { x };
                stack.push((format!("-{x}"), UNARY));
            }
            b's' | b'i' if t.data.is_empty() => {
                let (x, _) = stack.pop()?;
                stack.push((format!("{}({x})", if t.code == b's' { "str" } else { "int" }), u8::MAX));
            }
            c => {
                if let Some((op, prec)) = binary(c).filter(|_| t.data.is_empty()) {
                    let ((r, rp), (l, lp)) = (stack.pop()?, stack.pop()?);
                    open.last().is_none_or(|o| stack.len() >= o.base).then_some(())?;
                    let l = if lp < prec { format!("({l})") } else { l };
                    let r = if rp <= prec || r.starts_with('-') { format!("({r})") } else { r };
                    stack.push((format!("{l} {op} {r}"), prec));
                } else {
                    // 带负号的字面量当一元用（外面再套运算时要括号）。
                    let a = atom(t, cp)?;
                    let p = if a.starts_with('-') { UNARY } else { u8::MAX };
                    stack.push((a, p));
                }
            }
        }
    }
    match (stack.as_slice(), open.is_empty()) {
        ([_], true) => stack.pop().map(|x| x.0),
        _ => None,
    }
}

/// 记号串 → 文本（中缀；不行就后缀；再不行就十六进制）。
pub fn to_text(b: &[u8], cp: Codepage) -> String {
    let Some(ts) = tokens(b) else { return format!("hex{{{}}}", hex(b)) };
    if let Some(s) = infix(&ts, cp)
        && from_text(&s, cp).is_ok_and(|back| back == b)
    {
        return s;
    }
    let items: Vec<String> =
        ts.iter().map(|t| atom(t, cp).filter(|a| t.code != b'F' || !a.is_empty()).unwrap_or_else(|| format!("?{:02X}{{{}}}", t.code, hex(t.data)))).collect();
    let s = format!("rpn[{}]", items.join(" "));
    if from_text(&s, cp).is_ok_and(|back| back == b) { s } else { format!("hex{{{}}}", hex(b)) }
}

/// 记号串 → 文本（只读快速路径：跳过 `from_text` 往返核对，供预览与全局搜索使用）。
pub fn to_text_fast(b: &[u8], cp: Codepage) -> String {
    let Some(ts) = tokens(b) else { return format!("hex{{{}}}", hex(b)) };
    if let Some(s) = infix(&ts, cp) {
        return s;
    }
    let items: Vec<String> =
        ts.iter().map(|t| atom(t, cp).filter(|a| t.code != b'F' || !a.is_empty()).unwrap_or_else(|| format!("?{:02X}{{{}}}", t.code, hex(t.data)))).collect();
    format!("rpn[{}]", items.join(" "))
}

/// 文本 → 记号串。
pub fn from_text(s: &str, cp: Codepage) -> Result<Vec<u8>> {
    let s = s.trim();
    if let Some(h) = s.strip_prefix("hex{").and_then(|x| x.strip_suffix('}')) {
        return unhex(h);
    }
    let mut p = Parser { s, at: 0, cp };
    let mut out = Vec::new();
    if let Some(body) = s.strip_prefix("rpn[").and_then(|x| x.strip_suffix(']')) {
        p = Parser { s: body, at: 0, cp };
        p.space();
        while p.at < p.s.len() {
            if p.eat("?") {
                let n = p.s.get(p.at..p.at + 2).context(tr!("记号不对", "bad token"))?;
                let code = u8::from_str_radix(n, 16).context(tr!("记号不对", "bad token"))?;
                p.at += 2;
                ensure!(p.eat("{"), "{}", tr!("缺少 {", "{ expected"));
                let end = p.rest().find('}').context(tr!("缺少 }", "} expected"))?;
                push(&mut out, code, &unhex(p.rest().get(..end).unwrap_or_default())?)?;
                p.at += end + 1;
            } else {
                p.atom(&mut out)?;
            }
            p.space();
        }
        return Ok(out);
    }
    p.expr(&mut out, 0)?;
    p.space();
    ensure!(p.at == s.len(), "{}", trf!("表达式 {s} 在第 {} 个字节后存在多余内容", "expression {s}: unexpected text after byte {}", p.at));
    Ok(out)
}

/// 从 `s` 开头读一个表达式，返回记号串和用掉的字节数（给汇编器用：后面还有别的参数）。
pub fn read(s: &str, cp: Codepage) -> Result<(Vec<u8>, usize)> {
    let lead = s.len() - s.trim_start().len();
    let t = s.trim_start();
    if t.starts_with("hex{") {
        let end = t.find('}').context(tr!("缺少 }", "} expected"))?;
        return Ok((from_text(t.get(..=end).unwrap_or_default(), cp)?, lead + end + 1));
    }
    if t.starts_with("rpn[") {
        // 字符串里可能有 ]：跳过引号里的。
        let mut quote = None;
        for (i, c) in t.char_indices() {
            match (quote, c) {
                (None, '"' | '\'') => quote = Some(c),
                (Some(q), _) if q == c => quote = None,
                (None, ']') => return Ok((from_text(t.get(..=i).unwrap_or_default(), cp)?, lead + i + 1)),
                _ => {}
            }
        }
        bail!("{}", tr!("缺少 ]", "] expected"));
    }
    let mut p = Parser { s, at: 0, cp };
    let mut out = Vec::new();
    p.expr(&mut out, 0)?;
    Ok((out, p.at))
}

struct Parser<'a> {
    s: &'a str,
    at: usize,
    cp: Codepage,
}

impl<'a> Parser<'a> {
    fn rest(&self) -> &'a str {
        self.s.get(self.at..).unwrap_or_default()
    }

    fn space(&mut self) {
        self.at += self.rest().len() - self.rest().trim_start().len();
    }

    fn eat(&mut self, t: &str) -> bool {
        let ok = self.rest().starts_with(t);
        if ok {
            self.at += t.len();
        }
        ok
    }

    fn digits(&mut self) -> &'a str {
        let n = self.rest().find(|c: char| !c.is_ascii_digit()).unwrap_or(self.rest().len());
        let d = self.rest().get(..n).unwrap_or_default();
        self.at += n;
        d
    }

    /// 二元运算符（最长的先比）。
    fn peek_binary(&self) -> Option<(u8, &'static str, u8)> {
        let r = self.rest();
        BINARY
            .iter()
            .filter(|(_, op, _)| {
                r.strip_prefix(op).is_some_and(|after| {
                    if op.starts_with(|c: char| c.is_ascii_alphabetic()) {
                        !after.starts_with(|c: char| c.is_ascii_alphanumeric())
                    } else {
                        // `+=` 这类是赋值，不是运算。
                        op.len() > 1 || !after.starts_with('=')
                    }
                })
            })
            .max_by_key(|(_, op, _)| op.len())
            .copied()
    }

    fn expr(&mut self, out: &mut Vec<u8>, min: u8) -> Result<()> {
        self.unary(out)?;
        loop {
            let mark = self.at;
            self.space();
            let Some((code, op, prec)) = self.peek_binary().filter(|b| b.2 > min) else {
                self.at = mark;
                return Ok(());
            };
            self.at += op.len();
            self.expr(out, prec)?;
            push(out, code, &[])?;
        }
    }

    fn unary(&mut self, out: &mut Vec<u8>) -> Result<()> {
        self.space();
        if self.rest().starts_with('-') {
            // `-5:B` 是负的字面量；`-5` 是对 5 取负。
            let mark = self.at;
            self.at += 1;
            if !self.digits().is_empty() && self.eat(":") {
                self.at = mark;
                return self.atom(out);
            }
            self.at = mark + 1;
            self.unary(out)?;
            return push(out, b'R', &[]);
        }
        for (name, code) in [("str(", b's'), ("int(", b'i')] {
            if self.eat(name) {
                self.expr(out, 0)?;
                self.close()?;
                return push(out, code, &[]);
            }
        }
        if self.eat("(") {
            self.expr(out, 0)?;
            return self.close();
        }
        self.atom(out)
    }

    fn close(&mut self) -> Result<()> {
        self.space();
        ensure!(self.eat(")"), "{}", trf!("表达式里缺少 )：{}", "missing ) in expression: {}", self.rest()));
        Ok(())
    }

    fn atom(&mut self, out: &mut Vec<u8>) -> Result<()> {
        let r = self.rest();
        let first = r.chars().next().with_context(|| trf!("表达式不完整：{}", "incomplete expression: {}", self.s))?;
        match first {
            '"' | '\'' => {
                let end = r.get(1..).unwrap_or_default().find(first).with_context(|| trf!("字符串没有结尾：{r}", "unterminated string: {r}"))? + 2;
                let body = r.get(..end).unwrap_or_default();
                self.at += end;
                push(out, b'M', &encoding::encode(body, self.cp)?)
            }
            '@' | '$' | '#' | '`' => {
                self.at += 1;
                let id: u16 = self.digits().parse().with_context(|| trf!("变量编号不对：{r}", "bad variable id: {r}"))?;
                let [lo, hi] = id.to_le_bytes();
                let name = [first as u8, lo, hi];
                if !self.eat("(") {
                    return push(out, b'H', &name);
                }
                self.space();
                if self.eat(")") {
                    return push(out, b'v', &name);
                }
                push(out, b'V', &name)?;
                loop {
                    self.expr(out, 0)?;
                    self.space();
                    if !self.eat(",") {
                        break;
                    }
                    push(out, b',', &[])?;
                }
                self.close()?;
                let end = if self.eat(":") { self.digits().parse::<u8>().context(tr!("数组结尾的数不对", "bad array end value"))? } else { 0 };
                push(out, b')', &[end])
            }
            '-' | '0'..='9' => {
                let mark = self.at;
                let neg = self.eat("-");
                self.digits();
                // 浮点：有小数点或指数。
                let tail = self.rest();
                let float = tail.starts_with(['e', 'E']) || (tail.starts_with('.') && tail.get(1..2).is_some_and(|c| c.chars().all(|c| c.is_ascii_digit())));
                if float && !neg {
                    let n = tail.find(|c: char| !(c.is_ascii_digit() || matches!(c, '.' | 'e' | 'E'))).unwrap_or(tail.len());
                    // 指数的正负号。
                    let mut n = n;
                    if tail.get(..n).is_some_and(|t| t.ends_with(['e', 'E'])) && tail.get(n..).is_some_and(|t| t.starts_with(['+', '-'])) {
                        let after = tail.get(n + 1..).unwrap_or_default();
                        n += 1 + after.find(|c: char| !c.is_ascii_digit()).unwrap_or(after.len());
                    }
                    self.at += n;
                    let v: f64 = self.s.get(mark..self.at).unwrap_or_default().parse().with_context(|| trf!("数不对：{r}", "bad number: {r}"))?;
                    return push(out, b'F', &v.to_le_bytes());
                }
                let v: i64 = self.s.get(mark..self.at).unwrap_or_default().parse().with_context(|| trf!("数不对：{r}", "bad number: {r}"))?;
                let mut code = shortest(v);
                if self.eat(":") {
                    code = *self
                        .rest()
                        .as_bytes()
                        .first()
                        .filter(|c| b"BWIL".contains(c))
                        .with_context(|| trf!("整数的长度不对：{r}", "bad integer size: {r}"))?;
                    self.at += 1;
                }
                push_int(out, code, v)
            }
            _ => bail!("{}", trf!("无法解析的表达式：{r}", "cannot parse expression: {r}")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CP: Codepage = Codepage::Cp932;

    fn tok(list: &[(u8, &[u8])]) -> Vec<u8> {
        let mut o = Vec::new();
        list.iter().for_each(|(c, d)| push(&mut o, *c, d).unwrap());
        o
    }

    fn both(b: &[u8], text: &str) {
        assert_eq!(to_text(b, CP), text);
        assert_eq!(from_text(text, CP).unwrap(), b, "{text}");
        let (back, n) = read(&format!("{text}, x=1"), CP).unwrap();
        assert_eq!((back.as_slice(), n), (b, text.len()), "{text}");
    }

    #[test]
    fn infix_round_trips() {
        let a: &[u8] = b"@\xe8\x03";
        both(&tok(&[(b'B', &[5])]), "5");
        both(&tok(&[(b'W', &[5, 0])]), "5:W");
        both(&tok(&[(b'B', &[0xFB])]), "-5:B");
        both(&tok(&[(b'B', &[5]), (b'R', &[])]), "-5");
        both(&tok(&[(b'I', &100_000i32.to_le_bytes())]), "100000");
        both(&tok(&[(b'L', &(1i64 << 40).to_le_bytes())]), "1099511627776");
        both(&tok(&[(b'F', &1.5f64.to_le_bytes())]), "1.5");
        both(&tok(&[(b'F', &1e300f64.to_le_bytes())]), "1e300");
        both(&tok(&[(b'F', &2.5e-9f64.to_le_bytes())]), "2.5e-9");
        assert_eq!(from_text("1e+10", CP).unwrap(), tok(&[(b'F', &1e10f64.to_le_bytes())]));
        assert_eq!(from_text("2.5E+3", CP).unwrap(), tok(&[(b'F', &2.5e3f64.to_le_bytes())]));
        both(&tok(&[(b'M', b"\"\x82\xa0\\n\"")]), "\"あ\\n\"");
        both(&tok(&[(b'M', b"'a\"b'")]), "'a\"b'");
        both(&tok(&[(b'H', a), (b'B', &[1]), (b'+', &[]), (b'B', &[2]), (b'*', &[])]), "(@1000 + 1) * 2");
        both(&tok(&[(b'H', a), (b'B', &[1]), (b'B', &[2]), (b'*', &[]), (b'+', &[])]), "@1000 + 1 * 2");
        both(&tok(&[(b'B', &[1]), (b'B', &[2]), (b'B', &[3]), (b'-', &[]), (b'-', &[])]), "1 - (2 - 3)");
        both(&tok(&[(b'B', &[1]), (b'B', &[2]), (b'-', &[]), (b'B', &[3]), (b'-', &[])]), "1 - 2 - 3");
        both(&tok(&[(b'B', &[1]), (b'B', &[2]), (b'R', &[]), (b'+', &[])]), "1 + (-2)");
        both(&tok(&[(b'H', a), (b'B', &[5]), (b'S', &[]), (b'H', a), (b'B', &[9]), (b'Z', &[]), (b'&', &[])]), "@1000 <= 5 & @1000 >= 9");
        both(&tok(&[(b'H', a), (b'B', &[4]), (b'A', &[]), (b'B', &[4]), (b'=', &[])]), "@1000 band 4 == 4");
        both(&tok(&[(b'V', b"$\x05\0"), (b'B', &[1]), (b',', &[]), (b'H', a), (b')', b"\0"), (b'M', b"\"x\""), (b'+', &[])]), "$5(1, @1000) + \"x\"");
        both(&tok(&[(b'V', b"@\x05\0"), (b'B', &[1]), (b')', &[7])]), "@5(1):7");
        both(&tok(&[(b'v', b"@\x05\0")]), "@5()");
        both(&tok(&[(b'H', a), (b's', &[]), (b'M', b"\"\""), (b'+', &[]), (b'i', &[])]), "int(str(@1000) + \"\")");
        both(&tok(&[(b'H', a), (b'B', &[1]), (b'+', &[]), (b'R', &[])]), "-(@1000 + 1)");
    }

    #[test]
    fn anything_else_is_kept() {
        // 中缀写不出来的：后缀；不是记号串的：十六进制。
        both(&tok(&[(b'B', &[1]), (b'B', &[2])]), "rpn[1 2]");
        both(&tok(&[(b'+', &[])]), "rpn[?2B{}]");
        both(&tok(&[(b'M', b"\"a]\"b")]), "rpn[?4D{22615D2262}]");
        both(&tok(&[(b'M', b"\"a]b\""), (b'?', &[1])]), "rpn[\"a]b\" ?3F{01}]");
        both(b"\x42\x05\0\x01", "hex{42050001}");
        both(&[], "rpn[]");
        both(&tok(&[(b'F', &(-1.5f64).to_le_bytes())]), &format!("rpn[?46{{{}}}]", hex(&(-1.5f64).to_le_bytes())));
        for bad in ["", "1 +", "(1", "\"a", "@x", "5:Q", "300:B", "rpn[1", "1 2"] {
            assert!(from_text(bad, CP).is_err(), "{bad}");
        }
    }

    #[test]
    fn constants() {
        assert_eq!(constant(&tok(&[(b'M', b"\"a\\\\b\\n\x83\x5c\"")]), CP).unwrap(), b"a\\b\n\x83\x5c");
        // GBK 的前导字节 C0 在 cp932 里是单字节：按游戏的编码算。不认识的转义只丢掉反斜杠（引擎就是这样）。
        let t = tok(&[(b'M', b"\"\xc0\x5cn\"")]);
        assert_eq!((constant(&t, CP).unwrap(), constant(&t, Codepage::Gbk).unwrap()), (b"\xc0\n".to_vec(), b"\xc0\x5cn".to_vec()));
        assert_eq!(constant(&tok(&[(b'M', b"\"a\\qb\"")]), CP).unwrap(), b"aqb");
        let two = tok(&[(b'M', b"\"a\""), (b'M', b"'b'"), (b'+', &[])]);
        assert_eq!(strings(&two), [b"a", b"b"]);
        let new = map_strings(&two, |m, s| Ok([s, m.to_string().as_bytes()].concat())).unwrap();
        assert_eq!(to_text(&new, CP), "\"a0\" + 'b1'");
        assert!(map_strings(&two, |_, _| Ok(b"\"".to_vec())).is_err());
        assert_eq!(constant_int(&tok(&[(b'B', &[5]), (b'R', &[])])), Some(-5));
        assert!(constant(&tok(&[(b'B', &[5])]), CP).is_none());
    }
}
