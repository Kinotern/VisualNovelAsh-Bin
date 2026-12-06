//! 字符表和正文控制符。
//!
//! 脚本文本没有自己的转义：控制符、换行这些都是引用引擎内置的字符表——一个 256 项的字符串数组，`$T(n)` 是字节 n
//! 那个字符（编号随版本不同，见 [`crate::version`]）。反汇编和双行文本用同一套写法（[`vnab_core::control`]）：
//!
//! | 写法 | 字节 | 含义（框架的 `es.TX.CRPREPLACE`） |
//! |---|---|---|
//! | `\n` | EF F0 | 换行（R） |
//! | `\c` | EF F3 | 停下等点击（C） |
//! | `\p` | EF F2 | 翻页：清空文本框（P） |
//! | `\t` | 09 | 制表符 |
//! | `\xHH` | 其他 | 字节 HH 的字符；真正的回车换行是 `\x0D\x0A` |
//!
//! 双行文本里直接写在句子中；反汇编里连着的 `$T(a) + $T(b)` 写成 `<…>`，文件开头的 `.chars $T` 说明是哪个变量，
//! 两边逐字互换，不影响无损。

use std::borrow::Cow;

use anyhow::{Context, Result, bail, ensure};
use vnab_core::control::{Codes, Piece};

use crate::asm::text_line;
use crate::tables::Variable;
use crate::version::Version;

/// 控制符。
pub const CODES: Codes = Codes { named: &[(&[0xEF, 0xF0], 'n'), (&[0xEF, 0xF3], 'c'), (&[0xEF, 0xF2], 'p'), (&[0x09], 't')], hex: true };

/// 字符表的变量编号：随版本固定（[`Version::chars`]），变量表里要真有这个 256 项的字符串数组。
pub fn find(variables: &[Variable], version: &Version) -> Result<u16> {
    let ok = variables.iter().any(|v| v.id == version.chars && v.ty == 3 && v.dims == [256]);
    ensure!(
        ok,
        "{}",
        trf!(
            "变量表里的 ${} 不是字符表（256 项的字符串数组），和脚本版本 {} 不匹配",
            "${} in the variable table is not the character table (256 strings), which does not match script version {}",
            version.chars,
            version.number
        )
    );
    Ok(version.chars)
}

/// 文字里有没有按编码解不出来的字节（`{\xHH}`，128 以上的）。
pub fn undecodable(text: &str) -> bool {
    undecodable_count(text) > 0
}

/// 文字里按编码解不出来的字节有几处（`{\xHH}`，128 以上的）。
pub fn undecodable_count(text: &str) -> usize {
    text.split("{\\x").skip(1).filter(|r| r.get(..2).and_then(|h| u8::from_str_radix(h, 16).ok()).is_some_and(|b| b >= 0x80)).count()
}

/// 字节 → 表达式：`$T(a) + $T(b)`。
pub fn expression(bytes: &[u8], var: u16) -> String {
    bytes.iter().map(|b| format!("${var}({b})")).collect::<Vec<_>>().join(" + ")
}

/// 从 `s` 开头读连着的 `$T(a) + $T(b)…`：(字节, 用掉的长度)。
fn run_with(s: &str, head: &str) -> Option<(Vec<u8>, usize)> {
    if !s.starts_with(head) {
        return None;
    }
    let (mut bytes, mut used) = (Vec::new(), 0);
    loop {
        let rest = s.get(used..)?;
        let item = if bytes.is_empty() { rest.strip_prefix(head) } else { rest.strip_prefix(" + ").and_then(|r| r.strip_prefix(head)) };
        let one = item.and_then(|i| {
            let (n, after) = i.split_once(')')?;
            let v: u8 = n.parse().ok().filter(|v| *v > 0)?;
            // 写法要唯一；后面带标记（`)` 后的 `:n`）的不是普通引用。
            (v.to_string() == n && !after.starts_with(':')).then_some((v, rest.len() - after.len()))
        });
        match one {
            Some((v, n)) => {
                bytes.push(v);
                used += n;
            }
            None => return (!bytes.is_empty()).then_some((bytes, used)),
        }
    }
}

/// 整个表达式就是字符表里的几个字符。
pub fn constant(expr: &str, var: u16) -> Option<Vec<u8>> {
    let head = format!("${var}(");
    let (bytes, n) = run_with(expr, &head)?;
    (n == expr.len()).then_some(bytes)
}

/// 反汇编的一行是不是指令（不是说明、标签、正文）。
pub fn is_code(line: &str) -> bool {
    let t = line.trim_start();
    !t.is_empty() && !t.starts_with(['.', ';']) && !t.starts_with("LABEL ") && text_line(line).is_none()
}

/// 引号外的文本逐段处理；遇到引号外的 `;`（行尾注释）即原样保留并停止扫描。
fn outside(line: &str, mut f: impl FnMut(&str) -> Result<Option<(String, usize)>>) -> Result<String> {
    let mut out = String::with_capacity(line.len());
    let mut at = 0;
    while let Some(c) = line.get(at..).and_then(|r| r.chars().next()) {
        if c == ';' {
            out.push_str(line.get(at..).unwrap_or_default());
            break;
        }
        if matches!(c, '"' | '\'') {
            let end = line.get(at + 1..).and_then(|r| r.find(c)).map_or(line.len(), |e| at + 1 + e + 1);
            out.push_str(line.get(at..end).unwrap_or_default());
            at = end;
            continue;
        }
        match f(line.get(at..).unwrap_or_default())? {
            Some((s, n)) => {
                out.push_str(&s);
                at += n;
            }
            None => {
                out.push(c);
                at += c.len_utf8();
            }
        }
    }
    Ok(out)
}

fn fold_with<'a>(line: &'a str, var: u16, head: &str) -> Cow<'a, str> {
    if !line.contains(head) {
        return Cow::Borrowed(line);
    }
    let out = outside(line, |s| Ok(run_with(s, head).map(|(b, n)| (format!("<{}>", CODES.show(&b)), n))));
    match out {
        Ok(o) if o == line => Cow::Borrowed(line),
        Ok(o) if unfold(&o, var).is_ok_and(|back| back == line) => Cow::Owned(o),
        _ => Cow::Borrowed(line),
    }
}

/// 一行里的 `$T(a) + $T(b)` → `<…>`；换不回去的不换。
pub fn fold(line: &str, var: u16) -> String {
    let head = format!("${var}(");
    fold_with(line, var, &head).into_owned()
}

/// `<…>` → `$T(a) + $T(b)`。
pub fn unfold(line: &str, var: u16) -> Result<String> {
    if !line.contains("<\\") {
        return Ok(line.to_owned());
    }
    outside(line, |s| {
        let Some(body) = s.strip_prefix("<\\").map(|_| s.get(1..).unwrap_or_default()) else { return Ok(None) };
        let end = body.find('>').with_context(|| trf!("控制符缺少 >：{s}", "> expected after the control codes: {s}"))?;
        let codes = body.get(..end).unwrap_or_default();
        let mut bytes = Vec::new();
        for p in CODES.split(codes) {
            match p {
                Piece::Code(b) if !b.contains(&0) => bytes.extend(b),
                _ => bail!("{}", trf!("未知控制符 {codes}", "unknown control codes {codes}")),
            }
        }
        Ok(Some((expression(&bytes, var), end + 2)))
    })
}

/// 反汇编文本里的字符表引用全部换成 `<…>`，用到了就在开头写 `.chars $T`。
pub fn fold_text(text: &str, var: u16) -> String {
    let head = format!("${var}(");
    if !text.contains(&head) {
        return text.to_owned();
    }
    let mut out = String::with_capacity(text.len());
    let mut used = false;
    for line in text.split_inclusive('\n') {
        if is_code(line) && line.contains(&head) {
            let f = fold_with(line, var, &head);
            used |= f.as_ref() != line;
            out.push_str(&f);
        } else {
            out.push_str(line);
        }
    }
    // 放在 .encoding 后面。
    let at = out.find(".encoding ").and_then(|i| out.get(i..)?.find('\n').map(|n| i + n + 1));
    if let Some(at) = at.filter(|_| used) {
        out.insert_str(at, &format!(".chars ${var}\n"));
        return out;
    }
    if used { text.to_owned() } else { out }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_table_is_fixed_by_the_version() {
        let v = |id, dims: &[u32]| Variable { id, scope: 1, storage: None, script: 0, ty: 3, dims: dims.to_vec(), init: None };
        let version = Version::of(455).unwrap();
        assert_eq!(find(&[v(1, &[256]), v(92, &[256])], version).unwrap(), 92);
        assert!(find(&[v(1, &[256])], version).is_err() && find(&[v(92, &[255])], version).is_err());
        assert!(undecodable("a{\\x82}b") && !undecodable("{\\x0A}{\\x7B}5") && !undecodable("あ"));
    }

    #[test]
    fn codes_round_trip() {
        for (b, t) in
            [(&[0xEF, 0xF0][..], "\\n"), (&[0xEF, 0xF3, 0xEF, 0xF0], "\\c\\n"), (&[0xEF, 0xF2], "\\p"), (&[13, 10, 9, 34, 0xEF], "\\x0D\\x0A\\t\\x22\\xEF")]
        {
            assert_eq!(CODES.show(b), t);
            assert_eq!(constant(&expression(b, 127), 127).as_deref(), Some(b));
        }
        for no in ["$12(239)", "$127(0)", "$127(256)", "$127(@1)", "$127(13) + $5", "$127(013)", "$127(13):1", ""] {
            assert!(constant(no, 127).is_none(), "{no}");
        }
    }

    #[test]
    fn listings_fold_and_unfold() {
        let text = "; a\n.version 555\n.encoding cp932\n\n    1  WORD| $127(13) <\\n>\n    2  _ #0:s=$127(239) + $127(240)\n    3  GOSUB #0:s=\"$127(13)\" + $127(13) + $127(10) + \"<\\n>\", P:i=@1 < 3\n    4  IF cond:i=$1 == $127(239) + $127(243) | @2\n";
        let f = fold_text(text, 127);
        assert!(f.contains(".encoding cp932\n.chars $127\n") && f.contains("_ #0:s=<\\n>\n"), "{f}");
        assert!(
            f.contains("#0:s=\"$127(13)\" + <\\x0D\\x0A> + \"<\\n>\", P:i=@1 < 3") && f.contains("$1 == <\\c> | @2") && f.contains("WORD| $127(13) <\\n>"),
            "{f}"
        );
        let back: String =
            f.lines().filter(|l| !l.starts_with(".chars")).map(|l| if is_code(l) { unfold(l, 127).unwrap() } else { l.to_owned() } + "\n").collect();
        assert_eq!(back, text);
        assert_eq!(fold_text(text, 5), text);
        // 换完长度一样的也算换过。
        assert!(
            fold_text(
                ".encoding cp932
    1  _ $92(1)
",
                92
            )
            .contains(
                ".chars $92
"
            )
        );
        assert!(unfold("a <\\n", 1).is_err() && unfold("<\\q>", 1).is_err() && unfold("<\\x00>", 1).is_err());
        // 引号外的 `;` 注释保持原样不扫描。
        let commented = "    1  _ #0:s=$127(13)  ; → $127(13) <\\n> <\\bad>";
        assert_eq!(fold(commented, 127), "    1  _ #0:s=<\\x0D>  ; → $127(13) <\\n> <\\bad>");
        assert_eq!(unfold("    1  _ #0:s=<\\x0D>  ; → $127(13) <\\n> <\\bad>", 127).unwrap(), commented);
    }
}
