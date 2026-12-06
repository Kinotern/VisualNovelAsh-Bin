//! “格式化 JSON”：把 JSON 文本按 RFC 8259 严格读一遍，重新排成每级缩进两个空格的行，记下每行的缩进层数（预览画对齐辅助线用）。
//!
//! 只改空白：键的次序、字符串（连同转义的写法）、数字的写法都照原样搬，不经过解析成值再写出（不会把 `1.0` 写成 `1`、
//! 不会重排键）。读不了的（不是 JSON、缺逗号、多出东西……）报出第几行第几列、是什么问题，不猜着修。

/// 格式化好的行；`depth[i]` 是第 i 行的缩进层数。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pretty {
    pub lines: Vec<String>,
    pub depth: Vec<usize>,
}

/// 每级缩进。
pub const INDENT: &str = "  ";

/// 读不了：第几行第几列（都从 1 起，列按字符数），什么问题。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Error {
    pub line: usize,
    pub col: usize,
    pub what: String,
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&trf!("第 {} 行第 {} 列：{}", "line {}, column {}: {}", self.line, self.col, self.what))
    }
}

/// 嵌套的上限：再深就报错（不让递归把栈用完）。
const MAX_DEPTH: usize = 512;

/// 文件名是不是 `.json`（只看扩展名，不看内容猜）。
#[must_use]
pub fn is_json_name(name: &str) -> bool {
    let leaf = name.rsplit(['/', '\\']).next().unwrap_or(name);
    leaf.rsplit_once('.').is_some_and(|(_, e)| e.eq_ignore_ascii_case("json"))
}

/// 把 `lines`（预览的行，按 `\n` 接起来）格式化。开头的 BOM 照留在第一行前面。
pub fn format(lines: &[String]) -> Result<Pretty, Error> {
    let text = lines.join("\n");
    let mut r = Reader { s: &text, at: 0, out: Out::default() };
    if r.s.starts_with('\u{FEFF}') {
        r.at = '\u{FEFF}'.len_utf8();
        r.out.cur.push('\u{FEFF}');
    }
    r.ws();
    if r.at >= r.s.len() {
        return Err(r.err(tr!("没有内容", "nothing to read")));
    }
    r.value(0)?;
    r.ws();
    if r.at < r.s.len() {
        return Err(r.err(tr!("值后存在多余内容", "Unexpected trailing content after value")));
    }
    r.out.flush();
    Ok(Pretty { lines: r.out.lines, depth: r.out.depth })
}

#[derive(Default)]
struct Out {
    lines: Vec<String>,
    depth: Vec<usize>,
    cur: String,
    cur_depth: usize,
}

impl Out {
    fn newline(&mut self, depth: usize) {
        self.flush();
        self.cur = INDENT.repeat(depth);
        self.cur_depth = depth;
    }

    fn flush(&mut self) {
        self.lines.push(std::mem::take(&mut self.cur));
        self.depth.push(self.cur_depth);
    }
}

struct Reader<'a> {
    s: &'a str,
    at: usize,
    out: Out,
}

impl Reader<'_> {
    fn err(&self, what: &str) -> Error {
        let before = self.s.get(..self.at).unwrap_or(self.s);
        let line = before.matches('\n').count() + 1;
        let col = before.rsplit('\n').next().unwrap_or(before).chars().count() + 1;
        Error { line, col, what: what.to_owned() }
    }

    fn peek(&self) -> Option<u8> {
        self.s.as_bytes().get(self.at).copied()
    }

    fn ws(&mut self) {
        while matches!(self.peek(), Some(b' ' | b'\t' | b'\n' | b'\r')) {
            self.at += 1;
        }
    }

    fn value(&mut self, depth: usize) -> Result<(), Error> {
        if depth > MAX_DEPTH {
            return Err(self.err(&trf!("嵌套超过 {} 层", "nested deeper than {} levels", MAX_DEPTH)));
        }
        match self.peek() {
            Some(b'{') => self.container(depth, b'}'),
            Some(b'[') => self.container(depth, b']'),
            Some(b'"') => self.string(),
            Some(b'-' | b'0'..=b'9') => self.number(),
            Some(b't') => self.word("true"),
            Some(b'f') => self.word("false"),
            Some(b'n') => self.word("null"),
            None => Err(self.err(tr!("这里要一个值，文本却结束了", "a value is expected here, but the text ends"))),
            Some(_) => Err(self.err(tr!(
                "这里要一个值（对象、数组、字符串、数字、true、false、null）",
                "a value is expected here (object, array, string, number, true, false, null)"
            ))),
        }
    }

    /// 对象或数组：`close` 是 `}` 或 `]`。空的写成一行 `{}` / `[]`。
    fn container(&mut self, depth: usize, close: u8) -> Result<(), Error> {
        let open = if close == b'}' { '{' } else { '[' };
        self.at += 1;
        self.ws();
        if self.peek() == Some(close) {
            self.at += 1;
            self.out.cur.push(open);
            self.out.cur.push(char::from(close));
            return Ok(());
        }
        self.out.cur.push(open);
        loop {
            self.out.newline(depth + 1);
            if close == b'}' {
                if self.peek() != Some(b'"') {
                    return Err(self.err(tr!("这里要一个键（带双引号的字符串）", "a key (a string in double quotes) is expected here")));
                }
                self.string()?;
                self.ws();
                if self.peek() != Some(b':') {
                    return Err(self.err(tr!("键后面要冒号 :", "a colon : is expected after the key")));
                }
                self.at += 1;
                self.out.cur.push_str(": ");
                self.ws();
            }
            self.value(depth + 1)?;
            self.ws();
            match self.peek() {
                Some(b',') => {
                    self.at += 1;
                    self.out.cur.push(',');
                    self.ws();
                }
                Some(c) if c == close => {
                    self.at += 1;
                    self.out.newline(depth);
                    self.out.cur.push(char::from(close));
                    return Ok(());
                }
                _ if close == b'}' => return Err(self.err(tr!("这里要逗号 , 或 }", "a comma , or } is expected here"))),
                _ => return Err(self.err(tr!("这里要逗号 , 或 ]", "a comma , or ] is expected here"))),
            }
        }
    }

    /// 字符串：照原样搬（转义的写法不变），只查是不是合规。
    fn string(&mut self) -> Result<(), Error> {
        let start = self.at;
        self.at += 1;
        loop {
            let Some(c) = self.s.get(self.at..).and_then(|t| t.chars().next()) else {
                self.at = start;
                return Err(self.err(tr!("字符串没有结束的双引号", "the string has no closing double quote")));
            };
            match c {
                '"' => {
                    self.at += 1;
                    break;
                }
                '\\' => {
                    let esc = self.s.as_bytes().get(self.at + 1).copied();
                    match esc {
                        Some(b'"' | b'\\' | b'/' | b'b' | b'f' | b'n' | b'r' | b't') => self.at += 2,
                        Some(b'u') => {
                            let hex = self.s.get(self.at + 2..self.at + 6).filter(|h| h.bytes().all(|b| b.is_ascii_hexdigit()));
                            if hex.is_none() {
                                return Err(self.err(tr!("\\u 后面要四位十六进制数", "\\u must be followed by four hex digits")));
                            }
                            self.at += 6;
                        }
                        _ => {
                            return Err(self.err(tr!(
                                "未知的转义序列（仅支持 \\\" \\\\ \\/ \\b \\f \\n \\r \\t \\uXXXX）",
                                "unknown escape (only \\\" \\\\ \\/ \\b \\f \\n \\r \\t \\uXXXX)"
                            )));
                        }
                    }
                }
                c if u32::from(c) < 0x20 => {
                    return Err(
                        self.err(tr!("字符串里有没转义的控制字符（换行、制表符……）", "an unescaped control character (line break, tab…) in the string"))
                    );
                }
                c => self.at += c.len_utf8(),
            }
        }
        self.out.cur.push_str(self.s.get(start..self.at).unwrap_or_default());
        Ok(())
    }

    /// 数字：`-? (0 | [1-9][0-9]*) (. [0-9]+)? ([eE] [+-]? [0-9]+)?`，照原样搬。
    fn number(&mut self) -> Result<(), Error> {
        let start = self.at;
        let digits = |r: &mut Self| {
            let from = r.at;
            while r.peek().is_some_and(|b| b.is_ascii_digit()) {
                r.at += 1;
            }
            r.at - from
        };
        if self.peek() == Some(b'-') {
            self.at += 1;
        }
        match self.peek() {
            Some(b'0') => self.at += 1,
            Some(b'1'..=b'9') => {
                digits(self);
            }
            _ => return Err(self.err(tr!("负号后面要数字", "a digit is expected after the minus sign"))),
        }
        if self.peek() == Some(b'.') {
            self.at += 1;
            if digits(self) == 0 {
                return Err(self.err(tr!("小数点后面要数字", "a digit is expected after the decimal point")));
            }
        }
        if matches!(self.peek(), Some(b'e' | b'E')) {
            self.at += 1;
            if matches!(self.peek(), Some(b'+' | b'-')) {
                self.at += 1;
            }
            if digits(self) == 0 {
                return Err(self.err(tr!("指数后面要数字", "a digit is expected in the exponent")));
            }
        }
        if self.peek().is_some_and(|b| b.is_ascii_alphanumeric() || b == b'.') {
            return Err(self.err(tr!("数字的写法不对（前导 0、多余的字符……）", "malformed number (leading zero, extra characters…)")));
        }
        self.out.cur.push_str(self.s.get(start..self.at).unwrap_or_default());
        Ok(())
    }

    fn word(&mut self, w: &str) -> Result<(), Error> {
        let ok = self.s.get(self.at..).is_some_and(|t| t.starts_with(w)) && !self.s.as_bytes().get(self.at + w.len()).is_some_and(u8::is_ascii_alphanumeric);
        if !ok {
            return Err(self.err(tr!(
                "这里要一个值（对象、数组、字符串、数字、true、false、null）",
                "a value is expected here (object, array, string, number, true, false, null)"
            )));
        }
        self.at += w.len();
        self.out.cur.push_str(w);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lines(s: &str) -> Vec<String> {
        s.split('\n').map(str::to_owned).collect()
    }

    #[test]
    fn formats_with_indent_levels_and_keeps_tokens() {
        // 字符串里的转义（反斜杠 u00e9、反斜杠 n）照原样留着。
        let bs = char::from(92u8);
        let src = format!(r#"{{"b":1.0,"a":[1,-2e+3,{{"x":"{bs}u00e9{bs}n"}}],"e":{{}},"f":[],"t":true,"n":null}}"#);
        let p = format(&lines(&src)).unwrap();
        assert_eq!(
            p.lines,
            [
                "{",
                "  \"b\": 1.0,",
                "  \"a\": [",
                "    1,",
                "    -2e+3,",
                "    {",
                "      \"x\": \"\\u00e9\\n\"",
                "    }",
                "  ],",
                "  \"e\": {},",
                "  \"f\": [],",
                "  \"t\": true,",
                "  \"n\": null",
                "}"
            ]
        );
        assert_eq!(p.depth, [0, 1, 1, 2, 2, 2, 3, 2, 1, 1, 1, 1, 1, 0]);
        // 已格式化文本再次格式化结果一致；标量值占单行。
        assert_eq!(format(&p.lines).unwrap(), p);
        assert_eq!(format(&lines("  \"字\"  ")).unwrap().lines, ["\"字\""]);
        assert_eq!(format(&lines("\u{FEFF}[]")).unwrap().lines, ["\u{FEFF}[]"]);
    }

    #[test]
    fn errors_say_line_and_column() {
        let at = |s: &str| {
            let e = format(&lines(s)).unwrap_err();
            (e.line, e.col)
        };
        assert_eq!(at("{\n  \"a\": 1\n  \"b\": 2\n}"), (3, 3));
        assert_eq!(at("[1,]"), (1, 4));
        assert_eq!(at("{\"a\" 1}"), (1, 6));
        assert_eq!(at("[01]"), (1, 3));
        assert_eq!(at("\"abc"), (1, 1));
        assert_eq!(at("\"a\\x\""), (1, 3));
        assert_eq!(at("{} x"), (1, 4));
        assert_eq!(at("[tru]"), (1, 2));
        assert_eq!(at("  "), (1, 3));
        assert_eq!(at("{'a':1}"), (1, 2));
        assert_eq!(at("\"字\t\""), (1, 3));
        assert_eq!(at(&"[".repeat(MAX_DEPTH + 2)), (1, MAX_DEPTH + 2));
        assert!(format(&lines("[1 2]")).unwrap_err().to_string().contains('1'));
    }

    #[test]
    fn json_names() {
        assert!(is_json_name("data\\config\\Main.JSON") && is_json_name("a/b.json"));
        assert!(!is_json_name("json") && !is_json_name("a.jsonl") && !is_json_name("a.json.bak"));
    }
}
