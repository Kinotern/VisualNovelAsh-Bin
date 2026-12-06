//! Cubism 的 JSON（model3、motion3、physics3、pose3、exp3、userdata3、cdi3）：读成保留数字原文、键次序的树，
//! 照 Cubism Editor 的排版写回（制表符缩进、`"键": 值`、数组一项一行、空数组 `[]`、空对象 `{}`）。
//! 文件开头的 BOM、换行是 LF 还是 CRLF、末尾有没有换行照原文件记下（[`Style`]）。

use std::fmt::Write as _;

use anyhow::{Context, Result, bail, ensure};

/// 一个值。数字留着原文（`60.0` 和 `60` 不一样）。
#[derive(Debug, Clone, PartialEq)]
pub enum Json {
    Null,
    Bool(bool),
    Num(String),
    Str(String),
    Arr(Vec<Json>),
    Obj(Vec<(String, Json)>),
}

/// 排版里随文件不同的部分。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Style {
    pub bom: bool,
    pub crlf: bool,
    pub final_newline: bool,
}

impl Json {
    pub fn get(&self, key: &str) -> Option<&Json> {
        match self {
            Self::Obj(list) => list.iter().find(|(k, _)| k == key).map(|x| &x.1),
            _ => None,
        }
    }

    pub fn as_str(&self) -> Option<&str> {
        if let Self::Str(s) = self { Some(s) } else { None }
    }

    pub fn as_arr(&self) -> &[Json] {
        if let Self::Arr(v) = self { v } else { &[] }
    }

    pub fn as_f64(&self) -> Option<f64> {
        if let Self::Num(s) = self { s.parse().ok() } else { None }
    }
}

/// 是不是 JSON 的数字写法。
pub fn is_number(s: &str) -> bool {
    let b = s.as_bytes();
    let mut i = 0;
    let digits = |i: &mut usize| {
        let s = *i;
        while *i < b.len() && b[*i].is_ascii_digit() {
            *i += 1;
        }
        *i > s
    };
    if b.first() == Some(&b'-') {
        i += 1;
    }
    if b.get(i) == Some(&b'0') {
        i += 1;
    } else if !digits(&mut i) {
        return false;
    }
    if b.get(i) == Some(&b'.') {
        i += 1;
        if !digits(&mut i) {
            return false;
        }
    }
    if matches!(b.get(i), Some(b'e' | b'E')) {
        i += 1;
        if matches!(b.get(i), Some(b'+' | b'-')) {
            i += 1;
        }
        if !digits(&mut i) {
            return false;
        }
    }
    i == b.len()
}

struct Parser<'a> {
    b: &'a [u8],
    at: usize,
}

impl Parser<'_> {
    fn space(&mut self) {
        while self.at < self.b.len() && matches!(self.b[self.at], b' ' | b'\t' | b'\r' | b'\n') {
            self.at += 1;
        }
    }

    fn fail<T>(&self, what: &str) -> Result<T> {
        bail!("JSON: {what} at byte {}", self.at)
    }

    fn eat(&mut self, c: u8) -> bool {
        self.space();
        if self.b.get(self.at) == Some(&c) {
            self.at += 1;
            true
        } else {
            false
        }
    }

    fn value(&mut self, depth: usize) -> Result<Json> {
        ensure!(depth < 128, "JSON: nested too deep");
        self.space();
        match self.b.get(self.at) {
            Some(b'{') => {
                self.at += 1;
                let mut list: Vec<(String, Json)> = Vec::new();
                if self.eat(b'}') {
                    return Ok(Json::Obj(list));
                }
                loop {
                    self.space();
                    let k = self.string()?;
                    ensure!(!list.iter().any(|(x, _)| *x == k), "JSON: the key {k:?} appears twice");
                    if !self.eat(b':') {
                        return self.fail("expected ':'");
                    }
                    let v = self.value(depth + 1)?;
                    list.push((k, v));
                    if self.eat(b',') {
                        continue;
                    }
                    if self.eat(b'}') {
                        return Ok(Json::Obj(list));
                    }
                    return self.fail("expected ',' or '}'");
                }
            }
            Some(b'[') => {
                self.at += 1;
                let mut list = Vec::new();
                if self.eat(b']') {
                    return Ok(Json::Arr(list));
                }
                loop {
                    list.push(self.value(depth + 1)?);
                    if self.eat(b',') {
                        continue;
                    }
                    if self.eat(b']') {
                        return Ok(Json::Arr(list));
                    }
                    return self.fail("expected ',' or ']'");
                }
            }
            Some(b'"') => Ok(Json::Str(self.string()?)),
            Some(b't') if self.b[self.at..].starts_with(b"true") => {
                self.at += 4;
                Ok(Json::Bool(true))
            }
            Some(b'f') if self.b[self.at..].starts_with(b"false") => {
                self.at += 5;
                Ok(Json::Bool(false))
            }
            Some(b'n') if self.b[self.at..].starts_with(b"null") => {
                self.at += 4;
                Ok(Json::Null)
            }
            Some(b'-' | b'0'..=b'9') => {
                let s = self.at;
                while self.at < self.b.len() && matches!(self.b[self.at], b'-' | b'+' | b'.' | b'e' | b'E' | b'0'..=b'9') {
                    self.at += 1;
                }
                let t = std::str::from_utf8(&self.b[s..self.at])?;
                ensure!(is_number(t), "JSON: {t} is not a number (byte {s})");
                Ok(Json::Num(t.to_owned()))
            }
            _ => self.fail("expected a value"),
        }
    }

    fn string(&mut self) -> Result<String> {
        if self.b.get(self.at) != Some(&b'"') {
            return self.fail("expected a string");
        }
        self.at += 1;
        let mut out = Vec::new();
        loop {
            let Some(&c) = self.b.get(self.at) else { return self.fail("unterminated string") };
            self.at += 1;
            match c {
                b'"' => return String::from_utf8(out).context("JSON: a string is not UTF-8"),
                b'\\' => {
                    let Some(&e) = self.b.get(self.at) else { return self.fail("unterminated escape") };
                    self.at += 1;
                    let ch = match e {
                        b'"' => '"',
                        b'\\' => '\\',
                        b'/' => '/',
                        b'b' => '\u{8}',
                        b'f' => '\u{C}',
                        b'n' => '\n',
                        b'r' => '\r',
                        b't' => '\t',
                        b'u' => {
                            let hex = |p: &mut Self| -> Result<u32> {
                                let h = p.b.get(p.at..p.at + 4).context("JSON: truncated \\u")?;
                                p.at += 4;
                                Ok(u32::from_str_radix(std::str::from_utf8(h)?, 16)?)
                            };
                            let mut u = hex(self)?;
                            if (0xD800..0xDC00).contains(&u) && self.b[self.at..].starts_with(b"\\u") {
                                self.at += 2;
                                let lo = hex(self)?;
                                ensure!((0xDC00..0xE000).contains(&lo), "JSON: broken surrogate pair");
                                u = 0x10000 + ((u - 0xD800) << 10) + (lo - 0xDC00);
                            }
                            char::from_u32(u).context("JSON: bad \\u escape")?
                        }
                        _ => return self.fail("bad escape"),
                    };
                    out.extend(ch.encode_utf8(&mut [0; 4]).as_bytes());
                }
                c if c < 0x20 => return self.fail("control character in a string"),
                c => out.push(c),
            }
        }
    }
}

/// 读：内容、排版。
pub fn parse(b: &[u8]) -> Result<(Json, Style)> {
    let bom = b.starts_with(b"\xEF\xBB\xBF");
    let body = if bom { &b[3..] } else { b };
    let mut p = Parser { b: body, at: 0 };
    let v = p.value(0)?;
    p.space();
    ensure!(p.at == body.len(), "JSON: extra bytes after the value at byte {}", p.at);
    let crlf = body.windows(2).any(|w| w == b"\r\n");
    let final_newline = body.ends_with(b"\n");
    Ok((v, Style { bom, crlf, final_newline }))
}

fn quote(out: &mut String, s: &str) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{8}' => out.push_str("\\b"),
            '\u{C}' => out.push_str("\\f"),
            c if (c as u32) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

fn emit(out: &mut String, v: &Json, depth: usize, nl: &str) -> Result<()> {
    let tabs = |out: &mut String, n: usize| (0..n).for_each(|_| out.push('\t'));
    match v {
        Json::Null => out.push_str("null"),
        Json::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        Json::Num(n) => {
            ensure!(is_number(n), "JSON: {n} is not a number");
            out.push_str(n);
        }
        Json::Str(s) => quote(out, s),
        Json::Arr(list) if list.is_empty() => out.push_str("[]"),
        Json::Obj(list) if list.is_empty() => out.push_str("{}"),
        Json::Arr(list) => {
            out.push('[');
            for (i, x) in list.iter().enumerate() {
                out.push_str(nl);
                tabs(out, depth + 1);
                emit(out, x, depth + 1, nl)?;
                if i + 1 < list.len() {
                    out.push(',');
                }
            }
            out.push_str(nl);
            tabs(out, depth);
            out.push(']');
        }
        Json::Obj(list) => {
            out.push('{');
            for (i, (k, x)) in list.iter().enumerate() {
                out.push_str(nl);
                tabs(out, depth + 1);
                quote(out, k);
                out.push_str(": ");
                emit(out, x, depth + 1, nl)?;
                if i + 1 < list.len() {
                    out.push(',');
                }
            }
            out.push_str(nl);
            tabs(out, depth);
            out.push('}');
        }
    }
    Ok(())
}

/// 照 Cubism Editor 的排版写。
pub fn write(v: &Json, style: Style) -> Result<Vec<u8>> {
    let nl = if style.crlf { "\r\n" } else { "\n" };
    let mut out = String::new();
    emit(&mut out, v, 0, nl)?;
    if style.final_newline {
        out.push_str(nl);
    }
    let mut b = if style.bom { b"\xEF\xBB\xBF".to_vec() } else { Vec::new() };
    b.extend(out.into_bytes());
    Ok(b)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cubism_layout() {
        let text = "{\n\t\"Version\": 3,\n\t\"Meta\": {\n\t\t\"Fps\": 60.0,\n\t\t\"Loop\": true\n\t},\n\t\"Ids\": [],\n\t\"E\": {},\n\t\"S\": [\n\t\t\"a\\n\\\"\",\n\t\t-1.5\n\t]\n}";
        let (v, style) = parse(text.as_bytes()).unwrap();
        assert_eq!(style, Style::default());
        assert_eq!(v.get("Meta").and_then(|m| m.get("Fps")), Some(&Json::Num("60.0".into())));
        assert_eq!(write(&v, style).unwrap(), text.as_bytes());
        let crlf = text.replace('\n', "\r\n") + "\r\n";
        let (v2, s2) = parse(crlf.as_bytes()).unwrap();
        assert!(s2.crlf && s2.final_newline && v2 == v);
        assert_eq!(write(&v2, s2).unwrap(), crlf.as_bytes());
        for bad in ["{", "{\"a\":1,\"a\":2}", "[1,]", "01", "1.", "{\"a\" 1}", "\"\\x\"", "[1] 2"] {
            assert!(parse(bad.as_bytes()).is_err(), "{bad}");
        }
        assert!(is_number("-0.5e+3") && !is_number("+1") && !is_number(".5") && !is_number("1e"));
    }
}
