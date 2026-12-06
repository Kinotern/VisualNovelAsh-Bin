//! 反汇编文本的词法：带引号的字符串、方括号列表、`键=值`。

use anyhow::{Result, bail};

/// 加引号。没有 `'` 和控制字符时用单引号字面量（不转义，`bgd:\bg.bmp` 原样可读），
/// 否则用双引号并转义 `\` `"` 与控制字符。
pub fn quote(s: &str) -> String {
    if s.contains('\\') && !s.contains('\'') && !s.chars().any(|c| (c as u32) < 0x20) {
        return format!("'{s}'");
    }
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{{{:X}}}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// `quote` 的逆过程；`s` 含两端引号。
pub fn unquote(s: &str) -> Result<String> {
    if let Some(inner) = s.strip_prefix('\'').and_then(|s| s.strip_suffix('\'')) {
        return Ok(inner.to_owned());
    }
    let Some(inner) = s.strip_prefix('"').and_then(|s| s.strip_suffix('"')) else {
        bail!("{}", trf!("字符串 {s} 缺少引号", "String {s} is missing quotes"))
    };
    let mut out = String::with_capacity(inner.len());
    let mut chars = inner.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('\\') => out.push('\\'),
            Some('"') => out.push('"'),
            Some('n') => out.push('\n'),
            Some('r') => out.push('\r'),
            Some('t') => out.push('\t'),
            Some('u') => {
                let rest: String = chars.by_ref().take_while(|&c| c != '}').collect();
                let hex = rest.strip_prefix('{').unwrap_or(&rest);
                let code = u32::from_str_radix(hex, 16).ok().and_then(char::from_u32);
                out.push(code.ok_or_else(|| anyhow::anyhow!("{}", trf!("转义 \\u{{{hex}}} 无效", "Invalid escape \\u{{{hex}}}")))?);
            }
            other => bail!("{}", trf!("字符串里有无法识别的转义 \\{}", "Unrecognized escape \\{} in string", other.map(String::from).unwrap_or_default())),
        }
    }
    Ok(out)
}

/// 去掉行尾注释（`;` 之后，引号内的除外）。
/// 逐字符扫描，回调拿到“引号外、括号深度”信息：`f(下标, 字符, 是否在引号外, 括号深度)`。
/// 双引号内 `\` 转义下一个字符；单引号内没有转义。返回结束时是否还在引号里、括号深度。
fn scan(s: &str, mut f: impl FnMut(usize, char, bool, i32) -> bool) -> (bool, i32) {
    let (mut quote, mut escaped, mut depth) = (None::<char>, false, 0i32);
    for (i, c) in s.char_indices() {
        let outside = quote.is_none();
        match (quote, c) {
            (Some(_), _) if escaped => escaped = false,
            (Some('"'), '\\') => escaped = true,
            (Some(q), c) if c == q => quote = None,
            (None, '"' | '\'') => quote = Some(c),
            (None, '[' | '(') => depth += 1,
            (None, ']' | ')') => depth -= 1,
            _ => {}
        }
        if !f(i, c, outside, depth) {
            break;
        }
    }
    (quote.is_some(), depth)
}

/// 去掉行尾注释（`;` 之后，引号内的除外）。
pub fn strip_comment(line: &str) -> &str {
    let mut end = line.len();
    scan(line, |i, c, outside, _| {
        if c == ';' && outside {
            end = i;
            return false;
        }
        true
    });
    &line[..end]
}

/// 按空白切分，引号与方括号/圆括号内的空白不切。
pub fn tokens(line: &str) -> Result<Vec<&str>> {
    let mut out = Vec::new();
    let mut start = None;
    let (open, depth) = scan(line, |i, c, outside, depth| {
        if c.is_whitespace() && outside && depth == 0 {
            if let Some(s) = start.take() {
                out.push(&line[s..i]);
            }
        } else if start.is_none() {
            start = Some(i);
        }
        true
    });
    if open {
        bail!("{}", trf!("引号没有闭合", "Unclosed quote"));
    }
    if depth != 0 {
        bail!("{}", trf!("括号没有配对", "Unbalanced brackets"));
    }
    if let Some(s) = start {
        out.push(&line[s..]);
    }
    Ok(out)
}

/// 方括号列表 `[a, b, c]` → 各项文本（逗号分隔，引号与内层括号里的逗号不切）。
pub fn list_items(s: &str) -> Result<Vec<&str>> {
    let Some(inner) = s.strip_prefix('[').and_then(|s| s.strip_suffix(']')) else {
        bail!("{}", trf!("“{s}”不是 [ ] 列表", "\"{s}\" is not a [ ] list"))
    };
    let mut out = Vec::new();
    let mut start = 0;
    scan(inner, |i, c, outside, depth| {
        if c == ',' && outside && depth == 0 {
            out.push(inner[start..i].trim());
            start = i + 1;
        }
        true
    });
    let last = inner[start..].trim();
    if !last.is_empty() {
        out.push(last);
    }
    Ok(out)
}

/// 整数：十进制或 `0x` 十六进制，可带负号。
pub fn int(s: &str) -> Result<i64> {
    let (neg, body) = s.strip_prefix('-').map_or((false, s), |b| (true, b));
    let value = match body.strip_prefix("0x").or_else(|| body.strip_prefix("0X")) {
        Some(hex) => i64::from_str_radix(hex, 16),
        None => body.parse(),
    };
    let Ok(v) = value else { bail!("{}", trf!("“{s}”不是整数", "\"{s}\" is not an integer")) };
    Ok(if neg { -v } else { v })
}

pub fn int_as<T: TryFrom<i64>>(s: &str) -> Result<T> {
    let v = int(s)?;
    T::try_from(v).map_err(|_| anyhow::anyhow!("{}", trf!("{s} 超出了该字段的取值范围", "{s} is out of range for this field")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lexing() {
        let q = quote("a\"b\\c\nd\u{1}");
        assert_eq!(unquote(&q).unwrap(), "a\"b\\c\nd\u{1}");
        assert_eq!(tokens(r#"text  msg=1 res="a b; c" list=[1, "x y"]  ; 注释"#).unwrap()[..3], ["text", "msg=1", r#"res="a b; c""#]);
        assert_eq!(strip_comment(r#"a "b;c" ; d"#), r#"a "b;c" "#);
        assert_eq!(list_items(r#"[1, "a,b", (1, 2, 3)]"#).unwrap(), ["1", r#""a,b""#, "(1, 2, 3)"]);
    }
}
