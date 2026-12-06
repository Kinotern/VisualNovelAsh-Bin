//! FES 的反汇编文本：原文本身是引擎解释执行的脚本，这里只加排版，回编时去掉，内容一字不改。
//!
//! ```text
//! ;! vnab 反汇编：fes.int/config.fes
//! .fes encoding=cp932 newline=crlf end=newline layout=block
//!
//! #OBJECT FILE ID.0 DISP PRI PL
//!     ; 对象      FILE        ID.0  DISP  PRI  PL
//!     bg          sys_config  0     1     10   pl
//!
//! #START
//!     if ($801==0)
//!         pmask disp 1
//!     else
//!         pl disp 1
//!     endif
//! ```
//!
//! 加上的东西（回编时去掉）：
//! - 块（`#名字`）之间空一行；块里的行缩进 4 格，`if (…) / else / endif` 之间每层再缩进 4 格；
//! - `#OBJECT`、`#DEFINE` 块的各行按列对齐（原文是单个空格分隔），上面一行 `;` 注释写列名；
//! - `;` 开头的行是注释。
//!
//! 原文里以 `;` 开头的行（和“若干 `\` + `;`”开头的）前面加 `\`。原文的空行照留。排版后编不回原文的行（比如带引号、
//! 多个空格的对象行）不对齐、前面加 `\`。整份文件写出后会再编回去核对，对不上就写成 `layout=raw`（每行前面加 `\`，
//! 不排版）再核对一次，还是编不回就报错。换行不一致的写 `newline=mixed`，CR 写成 `{\x0D}`。`.fes` 行的 `encoding=`、
//! `newline=`、`end=`、`layout=` 都必填，缺了报错（不照原文件补）。

use std::fmt::Write as _;

use anyhow::{Context, Result, bail, ensure};

use crate::csv::{Newline, field};
use crate::text::Codepage;

/// 块里内容行的基本缩进。
const INDENT: usize = 4;

/// 原文 → 反汇编文本。`name` 写进开头注释。编不回原文时报错。
pub fn disasm(text: &str, name: &str, cp: Codepage) -> Result<String> {
    let nl = Newline::of(text);
    let flat = nl.flatten(text);
    let end = flat.ends_with('\n');
    let lines: Vec<&str> = flat.strip_suffix('\n').unwrap_or(&flat).split('\n').collect();
    for raw in [false, true] {
        let out = format(&lines, nl, end, name, cp, raw);
        if asm(&out).is_ok_and(|(t, _)| t == text) {
            return Ok(out);
        }
    }
    bail!("{}", tr!("FES 的文本编不回原文（行里有单独的换行符之类）", "the FES text does not convert back to the original"))
}

/// 显示宽度（全角字符算 2）。
fn width(s: &str) -> usize {
    s.chars().map(|c| if c.is_ascii() { 1 } else { 2 }).sum()
}

/// 块的种类：对齐的块（#OBJECT / #DEFINE）记下列名。
fn aligned_block(header: &str) -> Option<Vec<String>> {
    let mut it = header[1..].split(' ');
    match it.next()? {
        "OBJECT" => Some(std::iter::once(tr!("对象", "object").to_owned()).chain(it.map(str::to_owned)).collect()),
        "DEFINE" => Some(vec![tr!("类型", "type").to_owned(), tr!("名字", "name").to_owned()]),
        _ => None,
    }
}

/// 能对齐的行：非空、单空格分隔、没有引号。
fn alignable(line: &str) -> bool {
    !line.is_empty() && !line.contains('"') && !line.starts_with([';', '\\']) && line.split(' ').all(|t| !t.is_empty())
}

/// 要加 `\` 的行：`;` 开头的（否则会被当成排版注释），以及“若干 `\` + `;`”开头的（免得和前一种混淆）。
/// FES 自己以 `\` 开头的变量（如 `\201 = 8`）不受影响。
fn needs_escape(line: &str) -> bool {
    line.trim_start_matches('\\').starts_with(';')
}

/// `if (…)` 单独成行（后面没有命令）：开一个块。
fn opens_block(line: &str) -> bool {
    let Some(rest) = line.strip_prefix("if") else { return false };
    let rest = rest.trim_start();
    if !rest.starts_with('(') {
        return false;
    }
    let mut depth = 0;
    for (i, c) in rest.char_indices() {
        match c {
            '(' => depth += 1,
            ')' => {
                depth -= 1;
                if depth == 0 {
                    return rest[i + 1..].trim().is_empty();
                }
            }
            _ => {}
        }
    }
    false
}

fn first_word(line: &str) -> &str {
    line.split(' ').next().unwrap_or_default()
}

/// 这一行的缩进层数与之后的层数。
fn depth_step(line: &str, depth: usize) -> (usize, usize) {
    match first_word(line) {
        "else" => (depth.saturating_sub(1), depth),
        "endif" => (depth.saturating_sub(1), depth.saturating_sub(1)),
        _ if opens_block(line) => (depth, depth + 1),
        _ => (depth, depth),
    }
}

fn format(lines: &[&str], nl: Newline, end: bool, name: &str, cp: Codepage, raw: bool) -> String {
    let mut out = String::new();
    let title = if name.is_empty() { String::new() } else { trf!("：{name}", ": {name}") };
    let _ = writeln!(out, ";! {}{title}", tr!("vnab 反汇编", "vnab disassembly"));
    let _ = writeln!(
        out,
        ";! {}",
        tr!(
            "FES 画面脚本：缩进、块间空行、对齐、; 注释都是排版，回编时去掉；以 \\ 开头的行照原样",
            "FES screen script: indentation, blank lines between blocks, alignment and ; comments are layout only and are removed on assembly; lines starting with \\ are verbatim"
        )
    );
    let _ = writeln!(
        out,
        ".fes encoding={} newline={} end={} layout={}",
        cp.name(),
        nl.name(),
        if end { "newline" } else { "none" },
        if raw { "raw" } else { "block" }
    );
    if raw {
        for l in lines {
            let _ = writeln!(out, "\\{l}");
        }
        return out;
    }
    let mut any = false;
    let mut depth = 0;
    let mut i = 0;
    while i < lines.len() {
        let l = lines[i];
        if l.starts_with('#') {
            if any {
                out.push('\n');
            }
            let _ = writeln!(out, "{l}");
            any = true;
            depth = 0;
            i += 1;
            // 对齐的块：算各列宽度，列名注释 + 对齐的行。
            if let Some(cols) = aligned_block(l) {
                let end = lines[i..].iter().position(|x| x.starts_with('#')).map_or(lines.len(), |p| i + p);
                let rows: Vec<Vec<&str>> = lines[i..end].iter().map(|x| if alignable(x) { x.split(' ').collect() } else { Vec::new() }).collect();
                let n = rows.iter().map(Vec::len).max().unwrap_or(0).max(cols.len());
                let mut w = vec![0; n];
                for (k, c) in cols.iter().enumerate() {
                    w[k] = w[k].max(width(c));
                }
                for r in &rows {
                    for (k, t) in r.iter().enumerate() {
                        w[k] = w[k].max(width(t));
                    }
                }
                let row = |cells: &[&str]| -> String {
                    let mut s = String::new();
                    for (k, t) in cells.iter().enumerate() {
                        s.push_str(t);
                        if k + 1 < cells.len() {
                            s.push_str(&" ".repeat(w[k] - width(t) + 2));
                        }
                    }
                    s
                };
                if rows.iter().any(|r| !r.is_empty()) {
                    let names: Vec<&str> = cols.iter().map(String::as_str).collect();
                    let _ = writeln!(out, "{};! {}", " ".repeat(INDENT), row(&names));
                }
                for (k, x) in lines[i..end].iter().enumerate() {
                    match (x.is_empty(), rows[k].is_empty()) {
                        (true, _) => out.push('\n'),
                        // 对齐的行在注释的 `;! ` 之后对齐。
                        (false, false) => {
                            let _ = writeln!(out, "{}   {}", " ".repeat(INDENT), row(&rows[k]));
                        }
                        (false, true) => {
                            let _ = writeln!(out, "{}\\{x}", " ".repeat(INDENT));
                        }
                    }
                }
                i = end;
            }
            continue;
        }
        any = true;
        if l.is_empty() {
            out.push('\n');
            i += 1;
            continue;
        }
        let (d, next) = depth_step(l, depth);
        depth = next;
        let escape = if needs_escape(l) { "\\" } else { "" };
        let _ = writeln!(out, "{}{escape}{l}", " ".repeat(INDENT + 4 * d));
        i += 1;
    }
    out
}

/// `.fes` 行。
#[derive(Clone, Copy)]
struct Header {
    cp: Codepage,
    newline: Newline,
    end: bool,
    raw: bool,
}

/// `.fes` 行：`encoding=`、`newline=`、`end=`、`layout=` 都要写，缺了、写错了都报错。
fn header(line: &str) -> Result<Header> {
    let one_of = |key: &str, yes: &str, no: &str| -> Result<bool> {
        match field(line, key)? {
            v if v == yes => Ok(true),
            v if v == no => Ok(false),
            v => bail!("{}", trf!("无法识别 {key}={v}（仅支持 {yes} / {no}）", "unknown {key}={v} ({yes} / {no})")),
        }
    };
    let cp = Codepage::parse(field(line, "encoding")?)?;
    let newline = Newline::parse(field(line, "newline")?)?;
    Ok(Header { cp, newline, end: one_of("end", "newline", "none")?, raw: one_of("layout", "raw", "block")? })
}

/// 反汇编文本 → (原文, `.fes` 行写的编码)。没有 `.fes` 行、`.fes` 行缺项或写错了都报错。
pub fn asm(src: &str) -> Result<(String, Codepage)> {
    let mut lines = src.lines();
    let head = loop {
        let l = lines.next().context(tr!("没有 .fes 行（重新反汇编）", "there is no .fes line (disassemble again)"))?;
        if l.starts_with(".fes ") {
            break header(l)?;
        }
        ensure!(
            l.trim_start().starts_with(';') || l.trim().is_empty(),
            "{}",
            trf!(".fes 行前面有“{l}”：不是反汇编文本", "\"{l}\" before the .fes line: not a disassembly")
        );
    };
    let out = if head.raw { raw_lines(lines)? } else { block_lines(lines) };
    let mut text = out.join("\n");
    if head.end {
        text.push('\n');
    }
    Ok((head.newline.restore(&text), head.cp))
}

/// `layout=raw`：每行正好去掉一个 `\`。
fn raw_lines<'a>(lines: impl Iterator<Item = &'a str>) -> Result<Vec<String>> {
    lines
        .map(|l| {
            let body = l.strip_prefix('\\').with_context(|| trf!("layout=raw 的行要以 \\ 开头：{l}", "lines of layout=raw must start with \\: {l}"))?;
            Ok(body.to_owned())
        })
        .collect()
}

fn block_lines<'a>(lines: impl Iterator<Item = &'a str>) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut blanks = 0usize;
    let mut any = false;
    let mut depth = 0usize;
    let mut aligned = false;
    for line in lines {
        if line.is_empty() {
            blanks += 1;
            continue;
        }
        let trimmed = line.trim_start();
        // 排版加的注释。
        if trimmed.starts_with(';') {
            continue;
        }
        if line.starts_with('#') {
            // 块前面那一个空行是排版加的。
            if any && blanks > 0 {
                blanks -= 1;
            }
            out.extend(std::iter::repeat_n(String::new(), blanks));
            blanks = 0;
            out.push(line.to_owned());
            any = true;
            depth = 0;
            aligned = aligned_block(line).is_some();
            continue;
        }
        out.extend(std::iter::repeat_n(String::new(), blanks));
        blanks = 0;
        any = true;
        if aligned {
            // 对齐块：去掉缩进，`\` 开头的照原样，否则多个空格并成一个。
            out.push(match trimmed.strip_prefix('\\') {
                Some(v) => v.to_owned(),
                None => trimmed.split(' ').filter(|t| !t.is_empty()).collect::<Vec<_>>().join(" "),
            });
            continue;
        }
        // 先去掉这一行应有的缩进（照原文推出层数），再去 `\`。
        let unescape = |s: &str| if needs_escape(s) && s.starts_with('\\') { s[1..].to_owned() } else { s.to_owned() };
        let (d, _) = depth_step(&unescape(trimmed), depth);
        let want = INDENT + 4 * d;
        let lead = line.len() - trimmed.len();
        let body = unescape(&line[want.min(lead)..]);
        depth = depth_step(&body, depth).1;
        out.push(body);
    }
    out.extend(std::iter::repeat_n(String::new(), blanks));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_and_layout() {
        let src = "#DEFINE\r\nIMAGE bg\r\nBUTTON type_a[12]\r\n#OBJECT FILE DISP\r\nbg sys_config 1\r\nframe[0] \"a  b\" 2\r\n\r\n#START\r\nif ($801==0)\r\npmask disp 1\r\nif (x) wait 1\r\nelse\r\n; 注\r\npl disp 1\r\nendif\r\nnext WAIT\r\n";
        let t = disasm(src, "x.fes", Codepage::Cp932).unwrap();
        assert!(t.contains("        pmask disp 1\n") && t.contains("    else\n") && t.contains("        \\; 注\n"), "{t}");
        assert!(t.contains("IMAGE   bg") && t.contains("\\frame[0] \"a  b\" 2"), "{t}");
        assert_eq!(asm(&t).unwrap(), (src.to_owned(), Codepage::Cp932));
        assert!(t.contains("layout=block"));
        // 没有 .fes 行的不是反汇编文本；缺了哪一项、写错了都报错。
        assert!(asm("#START\r\nwait\r\n").is_err() && asm("").is_err());
        for (from, to) in [
            (" encoding=cp932", ""),
            (" newline=crlf", ""),
            (" end=newline", ""),
            (" layout=block", ""),
            ("encoding=cp932", "encoding=nope"),
            ("newline=crlf", "newline=x"),
            ("end=newline", "end=x"),
        ] {
            assert!(asm(&t.replacen(from, to, 1)).is_err(), "{from} → {to}");
        }
    }

    /// 混合换行、排版编不回的：退回逐行原样的写法，照样编得回。
    #[test]
    fn odd_texts_still_round_trip() {
        for src in [
            "#A\r\nx\ny\r\n",
            "a\rb\n",
            "",
            "\n",
            "\n\n#A\n\n\n#B",
            "  ; 缩进的注释\r\n\\; y\r\n\\\\; z",
            "#OBJECT A\r\n \r\nx  y\r\n",
            "#A\n   x\n\ty\n",
            "x ",
            "#OBJECT  A B\nq 1",
        ] {
            let t = disasm(src, "", Codepage::Cp932).unwrap();
            assert_eq!(asm(&t).unwrap().0, src, "{t}");
            assert_eq!(asm(&t.replace('\n', "\r\n")).unwrap().0, src, "{t}");
        }
        assert!(asm(".fes encoding=cp932 newline=lf end=newline layout=raw\nx\n").is_err());
    }
}
