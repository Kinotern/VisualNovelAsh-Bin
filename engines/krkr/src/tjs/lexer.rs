//! TJS2 的词法（照引擎的 tjsLex.cpp）。

use std::collections::HashMap;

use anyhow::{Context, Result, bail, ensure};

use super::ast::Value;

/// 一个记号。
#[derive(Debug, Clone, PartialEq)]
pub enum Token {
    Const(Value),
    Symbol(String),
    /// 保留字、符号。
    Mark(&'static str),
    RegExp {
        pattern: String,
        flags: String,
    },
    End,
}

const WORDS: &[&str] = &[
    "break",
    "continue",
    "const",
    "catch",
    "class",
    "case",
    "debugger",
    "default",
    "delete",
    "do",
    "extends",
    "export",
    "enum",
    "else",
    "function",
    "finally",
    "for",
    "global",
    "getter",
    "goto",
    "incontextof",
    "invalidate",
    "instanceof",
    "isvalid",
    "import",
    "int",
    "in",
    "if",
    "new",
    "octet",
    "protected",
    "property",
    "private",
    "public",
    "return",
    "real",
    "synchronized",
    "switch",
    "static",
    "setter",
    "string",
    "super",
    "typeof",
    "throw",
    "this",
    "try",
    "void",
    "var",
    "while",
    "with",
    "false",
    "true",
    "null",
    "NaN",
    "Infinity",
];

/// 是不是保留字。
pub fn is_word(s: &str) -> bool {
    WORDS.contains(&s)
}

/// 长的在前。
const MARKS: &[&str] = &[
    ">>>=", ">>>", ">>=", ">>", ">=", ">", "<<=", "<->", "<=", "<<", "<", "===", "==", "=>", "=", "!==", "!=", "!", "&&=", "&&", "&=", "&", "||=", "||", "|=",
    "|", "...", ".", "++", "+=", "+", "-=", "--", "-", "*=", "*", "/=", "/", "\\=", "\\", "%=", "%", "^=", "^", "[", "]", "(", ")", "~", "?", ":", ",", ";",
    "{", "}", "#", "$",
];

/// `@"…&a;…"` 读到哪了。
#[derive(Debug, Clone)]
struct Embed {
    quote: char,
    /// 式子在哪层括号里。
    level: usize,
    /// 前面已经有一段了。
    plus: bool,
    state: State,
    dollar: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    Start,
    Text,
    Inside,
    Done,
}

/// 词法分析。语法分析要告诉它下一个是正则、是裸名字。
#[derive(Debug, Clone)]
pub struct Lexer<'a> {
    src: &'a str,
    at: usize,
    /// 正在读的记号从哪开始。
    pub start: usize,
    level: usize,
    embeds: Vec<Embed>,
    queue: std::collections::VecDeque<Token>,
    defines: HashMap<String, i32>,
    ifs: usize,
}

impl<'a> Lexer<'a> {
    pub fn new(src: &'a str) -> Self {
        let mut l = Self {
            src,
            at: 0,
            start: 0,
            level: 0,
            embeds: Vec::new(),
            queue: std::collections::VecDeque::new(),
            defines: HashMap::from([("version".to_owned(), 0x0204_2400), ("kirikiriz".to_owned(), 1)]),
            ifs: 0,
        };
        if let Some(rest) = src.strip_prefix('\u{FEFF}') {
            l.at = src.len() - rest.len();
        }
        if l.rest().starts_with("#!") {
            l.line();
        }
        l
    }

    fn rest(&self) -> &'a str {
        self.src.get(self.at..).unwrap_or_default()
    }

    fn peek(&self) -> Option<char> {
        self.rest().chars().next()
    }

    fn bump(&mut self) -> Option<char> {
        let c = self.peek()?;
        self.at += c.len_utf8();
        Some(c)
    }

    fn line(&mut self) {
        while self.peek().is_some_and(|c| c != '\n' && c != '\r') {
            self.bump();
        }
    }

    fn space(&mut self) {
        while self.peek().is_some_and(char::is_whitespace) {
            self.bump();
        }
    }

    /// 跳过空白、注释。块注释可以套。
    fn skip(&mut self) -> Result<()> {
        loop {
            self.space();
            if self.rest().starts_with("//") {
                self.line();
            } else if self.rest().starts_with("/*") {
                let mut depth = 0usize;
                loop {
                    if self.rest().starts_with("/*") {
                        depth += 1;
                        self.at += 2;
                    } else if self.rest().starts_with("*/") {
                        depth -= 1;
                        self.at += 2;
                        if depth == 0 {
                            break;
                        }
                    } else if self.bump().is_none() {
                        bail!("{}", tr!("注释没有结束", "unterminated comment"));
                    }
                }
            } else {
                return Ok(());
            }
        }
    }

    /// 第几行（从 1 数）。
    pub fn row(&self) -> usize {
        self.src.get(..self.start).unwrap_or_default().matches('\n').count() + 1
    }

    /// 下一个是正则：从刚读的 `/` 重新读。
    pub fn regexp(&mut self) -> Result<Token> {
        self.at = self.start + 1;
        let (mut pattern, mut escaped) = (String::new(), false);
        loop {
            let c = self.bump().context(tr!("正则没有结束", "unterminated regular expression"))?;
            match c {
                '/' if !escaped => break,
                '\\' => escaped = !escaped,
                _ => escaped = false,
            }
            pattern.push(c);
        }
        let mut flags = String::new();
        while self.peek().is_some_and(|c| c.is_ascii_lowercase()) {
            flags.extend(self.bump());
        }
        Ok(Token::RegExp { pattern, flags })
    }

    /// 下一个记号；`bare`：保留字也当名字。
    pub fn next(&mut self, bare: bool) -> Result<Token> {
        if let Some(t) = self.queue.pop_front() {
            return Ok(t);
        }
        if let Some(t) = self.embedded()? {
            return Ok(t);
        }
        loop {
            self.skip()?;
            self.start = self.at;
            let Some(c) = self.peek() else {
                ensure!(self.ifs == 0, "{}", tr!("@if 没有 @endif", "@if without @endif"));
                return Ok(Token::End);
            };
            match c {
                '"' | '\'' => {
                    self.bump();
                    let (s, _) = self.text(c, false)?;
                    return Ok(Token::Const(Value::Str(s)));
                }
                '@' => {
                    self.bump();
                    self.space();
                    if let Some(q @ ('"' | '\'')) = self.peek() {
                        self.bump();
                        self.embeds.push(Embed { quote: q, level: self.level, plus: false, state: State::Start, dollar: false });
                        return self.next(false);
                    }
                    self.directive()?;
                    continue;
                }
                '0'..='9' => return Ok(Token::Const(self.number()?)),
                '.' if self.rest().chars().nth(1).is_some_and(|c| c.is_ascii_digit()) => return Ok(Token::Const(self.number()?)),
                '<' if self.rest().starts_with("<%") => return Ok(Token::Const(self.octet()?)),
                _ => {}
            }
            if let Some(m) = MARKS.iter().find(|m| self.rest().starts_with(**m)) {
                self.at += m.len();
                match *m {
                    "[" | "(" | "{" => self.level += 1,
                    "]" | ")" | "}" => self.level = self.level.saturating_sub(1),
                    _ => {}
                }
                return Ok(Token::Mark(if *m == "=>" { "," } else { m }));
            }
            ensure!(c.is_alphabetic() || c == '_' || c as u32 > 0x100, "{}", trf!("无法识别的字符 {c}", "unknown character {c}"));
            let mut word = String::new();
            while let Some(c) = self.peek()
                && (c.is_alphanumeric() || c == '_' || c as u32 > 0x100)
            {
                word.push(c);
                self.bump();
            }
            if bare {
                return Ok(Token::Symbol(word));
            }
            return Ok(match word.as_str() {
                "true" => Token::Const(Value::Int(1)),
                "false" => Token::Const(Value::Int(0)),
                "null" => Token::Const(Value::Null),
                "NaN" => Token::Const(Value::Real(f64::NAN)),
                "Infinity" => Token::Const(Value::Real(f64::INFINITY)),
                _ => match WORDS.iter().find(|w| **w == word) {
                    Some(w) => Token::Mark(w),
                    None => Token::Symbol(word),
                },
            });
        }
    }

    /// `@"…"`：`(字串 + string(式子) + …)`。
    fn embedded(&mut self) -> Result<Option<Token>> {
        let Some(e) = self.embeds.last_mut() else { return Ok(None) };
        let (quote, dollar) = (e.quote, e.dollar);
        match e.state {
            State::Start => {
                e.state = State::Text;
                Ok(Some(Token::Mark("(")))
            }
            State::Text => {
                let (s, end) = self.text(quote, true)?;
                let Some(e) = self.embeds.last_mut() else { return Ok(None) };
                let mut list = Vec::new();
                if !s.is_empty() {
                    if e.plus {
                        list.push(Token::Mark("+"));
                    }
                    list.push(Token::Const(Value::Str(s)));
                    e.plus = true;
                }
                match end {
                    End::Quote => e.state = State::Done,
                    End::Amp | End::Dollar => {
                        if e.plus {
                            list.push(Token::Mark("+"));
                        }
                        list.extend([Token::Mark("string"), Token::Mark("(")]);
                        e.plus = true;
                        e.dollar = end == End::Dollar;
                        e.state = State::Inside;
                        e.level = self.level;
                    }
                }
                if list.is_empty() {
                    return self.embedded();
                }
                let first = list.remove(0);
                self.queue.extend(list);
                Ok(Some(first))
            }
            State::Inside => {
                let level = e.level;
                self.skip()?;
                if self.level == level && self.peek() == Some(if dollar { '}' } else { ';' }) {
                    self.bump();
                    if let Some(e) = self.embeds.last_mut() {
                        e.state = State::Text;
                    }
                    return Ok(Some(Token::Mark(")")));
                }
                Ok(None)
            }
            State::Done => {
                let plus = e.plus;
                self.embeds.pop();
                if !plus {
                    self.queue.push_back(Token::Mark(")"));
                    return Ok(Some(Token::Const(Value::Str(String::new()))));
                }
                Ok(Some(Token::Mark(")")))
            }
        }
    }

    fn text(&mut self, quote: char, embed: bool) -> Result<(String, End)> {
        let mut out: Vec<u16> = Vec::new();
        let push = |out: &mut Vec<u16>, c: char| out.extend(c.encode_utf16(&mut [0; 2]).iter());
        let done = |out: Vec<u16>| String::from_utf16(&out).context(tr!("字串不是合法的 UTF-16", "the string is not valid UTF-16"));
        loop {
            let c = self.bump().context(tr!("字串没有结束", "unterminated string"))?;
            match c {
                '\\' => {
                    let c = self.bump().context(tr!("字串没有结束", "unterminated string"))?;
                    match c {
                        'x' | 'X' => {
                            let mut v = 0u32;
                            for _ in 0..4 {
                                let Some(d) = self.peek().and_then(|c| c.to_digit(16)) else { break };
                                v = v * 16 + d;
                                self.bump();
                            }
                            out.push(v as u16);
                        }
                        '0' => {
                            let mut v = 0u32;
                            while let Some(d) = self.peek().and_then(|c| c.to_digit(8)) {
                                v = v.wrapping_mul(8) + d;
                                self.bump();
                            }
                            out.push(v as u16);
                        }
                        'a' => out.push(7),
                        'b' => out.push(8),
                        'f' => out.push(12),
                        'n' => out.push(10),
                        'r' => out.push(13),
                        't' => out.push(9),
                        'v' => out.push(11),
                        c => push(&mut out, c),
                    }
                }
                c if c == quote => {
                    // 挨着的同种引号的字串接起来。
                    let back = self.at;
                    self.space();
                    if self.peek() == Some(quote) {
                        self.bump();
                        continue;
                    }
                    self.at = back;
                    return Ok((done(out)?, End::Quote));
                }
                '&' if embed => return Ok((done(out)?, End::Amp)),
                '$' if embed && self.peek() == Some('{') => {
                    self.bump();
                    return Ok((done(out)?, End::Dollar));
                }
                c => push(&mut out, c),
            }
        }
    }

    fn digits(&mut self, radix: u32) -> String {
        let mut s = String::new();
        while let Some(c) = self.peek()
            && c.is_digit(radix)
        {
            s.push(c);
            self.bump();
        }
        s
    }

    fn number(&mut self) -> Result<Value> {
        let bytes = self.rest().as_bytes();
        if let [b'0', mark, ..] = bytes {
            if matches!(mark, b'x' | b'X') {
                self.at += 2;
                return self.radix(16, 4);
            }
            if matches!(mark, b'b' | b'B') {
                self.at += 2;
                return self.radix(2, 1);
            }
        }
        // 0 开头、没有 8 9 小数点 e 的是八进制。
        let n = bytes.iter().take_while(|b| b.is_ascii_digit()).count();
        let next = bytes.get(n).copied();
        if n > 1 && bytes.first() == Some(&b'0') && !bytes[..n].iter().any(|b| matches!(b, b'8' | b'9')) && !matches!(next, Some(b'.' | b'e' | b'E')) {
            self.at += 1;
            return self.radix(8, 3);
        }
        let mut s = self.digits(10);
        let mut real = false;
        if self.peek() == Some('.') {
            real = true;
            self.bump();
            s.push('.');
            s.push_str(&self.digits(10));
        }
        if matches!(self.peek(), Some('e' | 'E')) {
            real = true;
            self.bump();
            s.push('e');
            self.space();
            if let Some(c @ ('+' | '-')) = self.peek() {
                self.bump();
                s.push(c);
                self.space();
            }
            s.push_str(&self.digits(10));
        }
        if real {
            let v = s.parse::<f64>().ok().with_context(|| trf!("数写错了：{s}", "bad number: {s}"))?;
            return Ok(Value::Real(v));
        }
        // 引擎按 64 位回绕。
        Ok(Value::Int(s.bytes().fold(0i64, |v, d| v.wrapping_mul(10).wrapping_add(i64::from(d - b'0')))))
    }

    /// 十六、八、二进制：可以有小数点、`p` 指数。
    fn radix(&mut self, radix: u32, bits: i32) -> Result<Value> {
        let whole = self.digits(radix);
        let dot = self.peek() == Some('.');
        let mut frac = String::new();
        if dot {
            self.bump();
            frac = self.digits(radix);
        }
        let mut exp = 0i32;
        let p = matches!(self.peek(), Some('p' | 'P'));
        if p {
            self.bump();
            self.space();
            let minus = self.peek() == Some('-');
            if minus || self.peek() == Some('+') {
                self.bump();
                self.space();
            }
            let s = self.digits(10);
            exp = s.parse::<i32>().ok().with_context(|| trf!("数写错了：p{s}", "bad number: p{s}"))?;
            if minus {
                exp = -exp;
            }
        }
        let fold = |s: &str| s.chars().filter_map(|c| c.to_digit(radix)).fold(0i64, |v, d| v.wrapping_shl(bits as u32) | i64::from(d));
        if !dot && !p {
            return Ok(Value::Int(fold(&whole)));
        }
        let mut v = whole.chars().filter_map(|c| c.to_digit(radix)).fold(0f64, |v, d| v * f64::from(radix) + f64::from(d));
        for (n, d) in frac.chars().filter_map(|c| c.to_digit(radix)).enumerate() {
            v += f64::from(d) * 2f64.powi(-bits * (n as i32 + 1));
        }
        Ok(Value::Real(v * 2f64.powi(exp)))
    }

    fn octet(&mut self) -> Result<Value> {
        self.at += 2;
        let (mut out, mut half) = (Vec::new(), None);
        loop {
            self.skip()?;
            if self.rest().starts_with("%>") {
                self.at += 2;
                out.extend(half);
                return Ok(Value::Octet(out));
            }
            let c = self.bump().context(tr!("octet 没有结束", "unterminated octet"))?;
            match (c.to_digit(16), half) {
                (Some(d), None) => half = Some(d as u8),
                (Some(d), Some(h)) => {
                    out.push(h << 4 | d as u8);
                    half = None;
                }
                (None, Some(h)) if c == ',' => {
                    out.push(h);
                    half = None;
                }
                _ => {}
            }
        }
    }

    /// `@set(…)`、`@if(…)`、`@endif`。
    fn directive(&mut self) -> Result<()> {
        let word: String = self.rest().chars().take_while(char::is_ascii_alphabetic).collect();
        self.at += word.len();
        match word.as_str() {
            "set" => {
                self.condition()?;
            }
            "if" => {
                if self.condition()? == 0 {
                    self.skip_if()?;
                } else {
                    self.ifs += 1;
                }
            }
            "endif" => {
                ensure!(self.ifs > 0, "{}", tr!("@endif 没有 @if", "@endif without @if"));
                self.ifs -= 1;
            }
            _ => bail!("{}", trf!("无法识别的 @{word}", "unknown @{word}")),
        }
        Ok(())
    }

    /// 跳到对应的 `@endif`。
    fn skip_if(&mut self) -> Result<()> {
        let mut depth = 1;
        while depth > 0 {
            self.skip()?;
            let c = self.bump().context(tr!("@if 没有 @endif", "@if without @endif"))?;
            if c != '@' {
                continue;
            }
            if self.rest().starts_with("if") {
                depth += 1;
            } else if self.rest().starts_with("endif") {
                depth -= 1;
                if depth == 0 {
                    self.at += 5;
                }
            }
        }
        Ok(())
    }

    fn condition(&mut self) -> Result<i32> {
        self.space();
        ensure!(self.bump() == Some('('), "{}", tr!("@if、@set 后面应当是括号", "@if and @set need parentheses"));
        let mut depth = 1;
        let mut s = String::new();
        loop {
            let c = self.bump().context(tr!("@if 的括号没有结束", "unterminated @if"))?;
            match c {
                '(' => depth += 1,
                ')' => {
                    depth -= 1;
                    if depth == 0 {
                        break;
                    }
                }
                _ => {}
            }
            s.push(c);
        }
        Pre { s: &s, at: 0, defines: &mut self.defines }.all()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum End {
    Quote,
    Amp,
    Dollar,
}

/// 预处理的式子（tjspp.y）。
struct Pre<'a> {
    s: &'a str,
    at: usize,
    defines: &'a mut HashMap<String, i32>,
}

impl Pre<'_> {
    const LEVELS: [&'static [&'static str]; 9] =
        [&["||"], &["&&"], &["|"], &["^"], &["&"], &["==", "!="], &["<=", ">=", "<", ">"], &["+", "-"], &["*", "/", "%"]];

    fn rest(&mut self) -> &str {
        let r = self.s.get(self.at..).unwrap_or_default();
        let t = r.trim_start();
        self.at += r.len() - t.len();
        t
    }

    fn all(&mut self) -> Result<i32> {
        let v = self.level(0)?;
        let rest = self.rest().to_owned();
        if let Some(tail) = rest.strip_prefix(',') {
            self.at = self.s.len() - tail.len();
            return self.all();
        }
        ensure!(rest.is_empty(), "{}", trf!("预处理的式子无法解析：{}", "cannot parse the preprocessor expression: {}", self.s));
        Ok(v)
    }

    fn level(&mut self, n: usize) -> Result<i32> {
        let Some(ops) = Self::LEVELS.get(n) else { return self.unary() };
        let mut a = self.level(n + 1)?;
        loop {
            let rest = self.rest();
            let Some(op) = ops.iter().find(|o| {
                let next = rest.get(o.len()..).and_then(|r| r.chars().next());
                rest.starts_with(**o) && !(matches!(**o, "|" | "&") && next == o.chars().next())
            }) else {
                return Ok(a);
            };
            self.at += op.len();
            let b = self.level(n + 1)?;
            let t = |x: bool| i32::from(x);
            a = match *op {
                "||" => t(a != 0 || b != 0),
                "&&" => t(a != 0 && b != 0),
                "|" => a | b,
                "^" => a ^ b,
                "&" => a & b,
                "==" => t(a == b),
                "!=" => t(a != b),
                "<=" => t(a <= b),
                ">=" => t(a >= b),
                "<" => t(a < b),
                ">" => t(a > b),
                "+" => a.wrapping_add(b),
                "-" => a.wrapping_sub(b),
                "*" => a.wrapping_mul(b),
                "/" => a.checked_div(b).context(tr!("除以零", "division by zero"))?,
                _ => a.checked_rem(b).context(tr!("除以零", "division by zero"))?,
            };
        }
    }

    fn unary(&mut self) -> Result<i32> {
        let rest = self.rest().to_owned();
        let c = rest.chars().next().with_context(|| trf!("预处理的式子无法解析：{}", "cannot parse the preprocessor expression: {}", self.s))?;
        match c {
            '!' | '-' | '+' | '~' => {
                self.at += 1;
                let v = self.unary()?;
                Ok(match c {
                    '!' => i32::from(v == 0),
                    '-' => v.wrapping_neg(),
                    '~' => !v,
                    _ => v,
                })
            }
            '(' => {
                self.at += 1;
                let v = self.level(0)?;
                ensure!(self.rest().starts_with(')'), "{}", trf!("预处理的式子无法解析：{}", "cannot parse the preprocessor expression: {}", self.s));
                self.at += 1;
                Ok(v)
            }
            '0'..='9' => {
                let word: String = rest.chars().take_while(char::is_ascii_alphanumeric).collect();
                self.at += word.len();
                let v = match word.strip_prefix("0x") {
                    Some(h) => i64::from_str_radix(h, 16),
                    None => word.parse(),
                };
                Ok(v.ok().with_context(|| trf!("数写错了：{word}", "bad number: {word}"))? as i32)
            }
            c if c.is_alphabetic() || c == '_' => {
                let word: String = rest.chars().take_while(|c| c.is_alphanumeric() || *c == '_').collect();
                self.at += word.len();
                let after = self.rest();
                if after.starts_with('=') && !after.starts_with("==") {
                    self.at += 1;
                    let v = self.level(0)?;
                    self.defines.insert(word, v);
                    return Ok(v);
                }
                // 引擎：没定义的是 0。
                Ok(self.defines.get(&word).copied().unwrap_or(0))
            }
            _ => bail!("{}", trf!("预处理的式子无法解析：{}", "cannot parse the preprocessor expression: {}", self.s)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn number_radices_and_edge_cases() {
        let one = |src: &str| {
            let mut l = Lexer::new(src);
            match l.next(false).unwrap() {
                Token::Const(v) => v,
                other => panic!("{src}: {other:?}"),
            }
        };
        assert_eq!(one("0X10"), Value::Int(16));
        assert_eq!(one("0xFF"), Value::Int(255));
        assert_eq!(one("0B1010"), Value::Int(10));
        assert_eq!(one("0b11"), Value::Int(3));
        assert_eq!(one("0755"), Value::Int(0o755));
        assert_eq!(one("089"), Value::Int(89));
        assert_eq!(one("01.5"), Value::Real(1.5));
        assert_eq!(one("01E2"), Value::Real(100.0));
        assert_eq!(one("0"), Value::Int(0));
    }
}
