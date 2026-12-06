//! 反汇编文本的词法与操作数写法（反汇编、回编共用）。
//!
//! 操作数（标志低 4 位 = 类型，0x20 有符号，0x80 宽，0x10 取内存，0x40 弹栈）：
//! ```text
//! 123  0x1F  -4  @标签            标志 0x03（u32 直接值）；标签按地址换算
//! "文字"@0x20  "文字"             标志 0x03：前者就是这个地址（核对那里的字符串），后者按内容找、没有就新增
//! i32(-4)  f32(1.5)  u8(3)        其他类型的直接值（f32 也可写 0x 开头的位模式）
//! u32[0x80]                       取存储区 0x80 处的值
//! i32(pop)  f32[pop]              从栈上弹出值 / 弹出地址再取值；4 字节值非零时写 pop:0x..
//! w.i8[pop]                       宽标志 0x80
//! k6(…)  sk0(…)                   类型 0、5–15（引擎按 32 位原值读）
//! ```

use std::fmt::Write as _;

use anyhow::{Context, Result, bail, ensure};

use super::Operand;

/// 类型名（不含取内存 / 弹栈）。
pub fn type_name(flag: u8) -> String {
    let base = match (flag & 0x0F, flag & 0x20 != 0) {
        (1, false) => "u8".to_owned(),
        (1, true) => "i8".to_owned(),
        (2, false) => "u16".to_owned(),
        (2, true) => "i16".to_owned(),
        (3, false) => "u32".to_owned(),
        (3, true) => "i32".to_owned(),
        (4, false) => "f32".to_owned(),
        (4, true) => "sf32".to_owned(),
        (k, false) => format!("k{k}"),
        (k, true) => format!("sk{k}"),
    };
    if flag & 0x80 != 0 { format!("w.{base}") } else { base }
}

pub fn parse_type(name: &str) -> Option<u8> {
    let (wide, rest) = match name.strip_prefix("w.") {
        Some(r) => (0x80u8, r),
        None => (0u8, name),
    };
    let base = match rest {
        "u8" => 0x01,
        "i8" => 0x21,
        "u16" => 0x02,
        "i16" => 0x22,
        "u32" => 0x03,
        "i32" => 0x23,
        "f32" => 0x04,
        "sf32" => 0x24,
        _ => {
            let (signed, digits) = if let Some(d) = rest.strip_prefix("sk") { (0x20u8, d) } else { (0u8, rest.strip_prefix('k')?) };
            if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) || (digits.len() > 1 && digits.starts_with('0')) {
                return None;
            }
            let k: u8 = digits.parse().ok()?;
            if k > 15 || (1..=4).contains(&k) {
                return None;
            }
            signed | k
        }
    };
    Some(wide | base)
}

/// 无符号数：小的写十进制，大的写十六进制。
pub fn uint(v: u32) -> String {
    if v < 0x10000 { v.to_string() } else { format!("0x{v:X}") }
}

/// 直接值按类型写：f32 写小数（非有限值写位模式），有符号写负数，其余写无符号数。
/// 带宽标志的值引擎按 32 位原样读（cs2.exe 0x522AEF），一律写十六进制。
fn value(flag: u8, v: u32) -> String {
    let f = f32::from_bits(v);
    if flag & 0x80 != 0 {
        return format!("0x{v:X}");
    }
    match (flag & 0x0F, flag & 0x20 != 0) {
        (4, _) if f.is_finite() => format!("{f:?}"),
        (4, _) => format!("0x{v:08X}"),
        (_, true) => (v as i32).to_string(),
        _ => uint(v),
    }
}

/// 写一个操作数；`direct` 是直接值的另一种写法（标签、字符串），没有则按类型写数字。
pub fn operand(o: Operand, direct: Option<String>) -> String {
    let ty = type_name(o.flag);
    let pop = if o.value == 0 { "pop".to_owned() } else { format!("pop:0x{:X}", o.value) };
    match o.flag & (Operand::MEM | Operand::POP) {
        0 if o.flag == Operand::IMM => direct.unwrap_or_else(|| uint(o.value)),
        // f32 直接值写成小数（`1.0`），不再带类型名。
        0 if o.flag == 0x04 && direct.is_none() && f32::from_bits(o.value).is_finite() => float(f32::from_bits(o.value)),
        0 => format!("{ty}({})", direct.unwrap_or_else(|| value(o.flag, o.value))),
        Operand::MEM => format!("{ty}[0x{:X}]", o.value),
        Operand::POP => format!("{ty}({pop})"),
        _ => format!("{ty}[{pop}]"),
    }
}

/// 解析一个操作数；`direct` 负责把 `@标签`、`"字符串"` 换算成值。
pub fn parse_operand(tok: &str, direct: &mut dyn FnMut(&str) -> Result<u32>) -> Result<Operand> {
    let imm = |v| Operand { flag: Operand::IMM, value: v };
    if tok.starts_with('@') || tok.starts_with('"') {
        return Ok(imm(direct(tok)?));
    }
    if is_float(tok) {
        let f: f32 = tok.parse().with_context(|| trf!("“{tok}”不是小数", "\"{tok}\" is not a number"))?;
        return Ok(Operand { flag: 0x04, value: f.to_bits() });
    }
    let Some(open) = tok.find(['(', '[']) else { return Ok(imm(int(tok)?)) };
    let close = if tok.as_bytes()[open] == b'(' { ')' } else { ']' };
    let inner = tok[open + 1..].strip_suffix(close).with_context(|| trf!("“{tok}”缺少右括号", "\"{tok}\" is missing the closing bracket"))?;
    let name = &tok[..open];
    let mut flag = parse_type(name).with_context(|| trf!("未知类型“{name}”", "unknown type \"{name}\""))?;
    if close == ']' {
        flag |= Operand::MEM;
    }
    let value = if let Some(rest) = inner.strip_prefix("pop") {
        flag |= Operand::POP;
        match rest.strip_prefix(':') {
            Some(v) => int(v)?,
            None if rest.is_empty() => 0,
            None => bail!("{}", trf!("“{tok}”写法不对", "\"{tok}\" is malformed")),
        }
    } else if close == ']' {
        int(inner)?
    } else if inner.starts_with('@') || inner.starts_with('"') {
        direct(inner)?
    } else if flag & 0x0F == 4 && !inner.starts_with("0x") {
        inner.parse::<f32>().with_context(|| trf!("“{inner}”不是小数", "\"{inner}\" is not a number"))?.to_bits()
    } else {
        int(inner)?
    };
    Ok(Operand { flag, value })
}

/// 小数的写法：Rust 的最短往返形式，保证有小数点或指数（`1.0`、`6.2831855`、`1e-7`）。
pub fn float(f: f32) -> String {
    let s = format!("{f:?}");
    if s.contains(['.', 'e']) { s } else { format!("{s}.0") }
}

/// 不带类型名的小数直接值（`1.0`、`-0.5`、`1e-7`）：没有 0x 前缀、含小数点或指数。
pub fn is_float(tok: &str) -> bool {
    let t = tok.strip_prefix('-').unwrap_or(tok);
    t.starts_with(|c: char| c.is_ascii_digit()) && !t.starts_with("0x") && t.contains(['.', 'e']) && t.parse::<f32>().is_ok()
}

/// 整数：十进制（可为负，按 32 位补码）或 0x 十六进制。
pub fn int(s: &str) -> Result<u32> {
    let bad = || trf!("“{s}”不是整数", "\"{s}\" is not an integer");
    if let Some(h) = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
        return u32::from_str_radix(h, 16).with_context(bad);
    }
    if s.starts_with('-') {
        return s.parse::<i32>().map(|v| v as u32).with_context(bad);
    }
    s.parse::<u32>().with_context(bad)
}

/// 加双引号并转义 `\` `"` 与控制字符。
pub fn quote(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                let _ = write!(out, "\\u{{{:X}}}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// `quote` 的逆过程；`s` 含两端引号。
pub fn unquote(s: &str) -> Result<String> {
    let inner = s
        .strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .filter(|_| s.len() >= 2)
        .with_context(|| trf!("字符串 {s} 缺少引号", "string {s} is missing quotes"))?;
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
                let hex: String = chars.by_ref().take_while(|&c| c != '}').collect();
                let hex = hex.trim_start_matches('{');
                let c = u32::from_str_radix(hex, 16).ok().and_then(char::from_u32);
                out.push(c.with_context(|| trf!("转义 \\u{{{hex}}} 无效", "invalid escape \\u{{{hex}}}"))?);
            }
            other => bail!("{}", trf!("字符串里有无法识别的转义 \\{}", "unrecognized escape \\{} in string", other.map(String::from).unwrap_or_default())),
        }
    }
    Ok(out)
}

/// 切分一行：去掉 `;` 注释（引号内的除外），按空白分词，引号内的空白不切。
pub fn tokens(line: &str) -> Result<Vec<&str>> {
    let mut out = Vec::new();
    let (mut start, mut quoted, mut escaped) = (None::<usize>, false, false);
    let mut end = line.len();
    for (i, c) in line.char_indices() {
        if quoted {
            match c {
                _ if escaped => escaped = false,
                '\\' => escaped = true,
                '"' => quoted = false,
                _ => {}
            }
        } else if c == ';' {
            end = i;
            break;
        } else if c.is_whitespace() {
            if let Some(s) = start.take() {
                out.push(&line[s..i]);
            }
        } else {
            start.get_or_insert(i);
            quoted = c == '"';
        }
    }
    ensure!(!quoted, "{}", tr!("字符串缺少右引号", "string is missing its closing quote"));
    if let Some(s) = start {
        out.push(&line[s..end]);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn operands() {
        let mut seven = |_: &str| -> Result<u32> { Ok(7) };
        for flag in [0x03u8, 0x04, 0x13, 0x33, 0x43, 0x53, 0x63, 0x74, 0x86, 0xA1, 0xD6, 0xE1, 0xF1, 0x06, 0x24, 0x05] {
            for value in [0u32, 1, 0x80, 0xFFFF_FFFC, 0x3FC0_0000, 0x7FC0_0001, 0x8000_0000] {
                let o = Operand { flag, value };
                let text = operand(o, None);
                assert_eq!(parse_operand(&text, &mut seven).unwrap(), o, "{text}");
            }
        }
        assert_eq!(operand(Operand { flag: 0x04, value: 1.5f32.to_bits() }, None), "1.5");
        assert_eq!(operand(Operand { flag: 0x04, value: 1.0f32.to_bits() }, None), "1.0");
        for f in [0.0f32, -0.0, 1e-7, 6.283_185_5, -1e20, f32::MIN_POSITIVE] {
            let t = operand(Operand { flag: 0x04, value: f.to_bits() }, None);
            assert_eq!(parse_operand(&t, &mut seven).unwrap().value, f.to_bits(), "{t}");
        }
        assert_eq!(operand(Operand { flag: 0x73, value: 0 }, None), "i32[pop]");
        assert_eq!(parse_operand("@x", &mut seven).unwrap(), Operand { flag: 3, value: 7 });
    }

    #[test]
    fn lexing() {
        assert_eq!(tokens(r#"  push "a b;\"c" ; 注释"#).unwrap(), ["push", r#""a b;\"c""#]);
        assert_eq!(tokens("call @fn_0010 args=4;x").unwrap(), ["call", "@fn_0010", "args=4"]);
        let s = "引号\"\\\n\u{1}";
        assert_eq!(unquote(&quote(s)).unwrap(), s);
    }

    #[test]
    fn parse_type_roundtrips_all_flags() {
        for f in 0..=u8::MAX {
            let name = type_name(f);
            let want = f & !(Operand::MEM | Operand::POP);
            assert_eq!(parse_type(&name), Some(want), "flag={f:#04x}, name={name}");
        }
        for bad in ["", "k1", "k4", "sk1", "sk4", "k16", "sk16", "k00", "k05", "k+5", "w.k2", "w.w.u8", "u64"] {
            assert_eq!(parse_type(bad), None, "should reject {bad:?}");
        }
    }
}
