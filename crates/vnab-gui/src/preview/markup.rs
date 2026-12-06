//! 引擎无关的通用脚本内联控制符识别（供阅读 / 表格 / 结构 / 修改视图突出标记）：
//!
//! 识别常见视觉小说脚本文本里的内联控制记号，不改动任何原始字符与字节偏移：
//! - `%...;` 字体 / 字号 / 样式控制符（如 `%f源ノ角ゴシックB;`、`%fuser;`、`%150;`、`%b;`、`%i;`）
//! - `#hex;` / `#;` 颜色控制符与重置符（如 `#80ff88c0;`、`#ff0000;`、`#;`）
//! - `{\x0A}` / `{\x0D}` 十六进制控制字节占位符
//! - `[r]` / `[l]` / `[p]` / `[wait ...]` / `[漢字'かんじ]` 等短标签与注音控制符（自动避开 JSON/PSB 数组语法）
//!
//! 常规转义换行 / 制表符（`\n` / `\r` / `\t`）不作为重点控制符标出，避免干扰脚本源码与普通文本阅读。

use std::ops::Range;

/// 文本行在阅读 / 差异 / 修改视图中的语义分类，用于区分程序生成的说明注释、原文件注释与头指令。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LineKind {
    /// 普通正文 / 代码 / 键值行（启用内联控制符高亮）。
    Normal,
    /// `vnab` 工具自己生成的说明注释（`#!` / `//!` / `;!` 开头）。
    ToolComment,
    /// 游戏原文件自带注释（`;` / `//` / `#` 开头，排除 `#!`、颜色控制符与头指令）。
    Comment,
    /// 脚本 / 反汇编头指令（如 `#encoding cp932`、`#v1`、`#bp`、`#psb v3`、`#export` 等 `#<ascii_ident>`）。
    Directive,
}

/// 判定一行文本的语义类别。
#[must_use]
pub fn line_kind(line: &str) -> LineKind {
    if vnab_core::text::is_tool_comment(line) {
        return LineKind::ToolComment;
    }
    let t = line.trim_start_matches('\u{FEFF}').trim_start();
    if t.starts_with("//") || t.starts_with(';') {
        return LineKind::Comment;
    }
    if t.starts_with('#') {
        // 以内联颜色控制符开头的正文（如 `#80ff88c0;台词`、`#;台词`）按普通正文处理，不误作注释。
        if scan_color(t.as_bytes(), 0).is_some() {
            return LineKind::Normal;
        }
        if is_hash_directive(t) {
            return LineKind::Directive;
        }
        return LineKind::Comment;
    }
    LineKind::Normal
}

/// 识别 `#encoding` / `#v1` / `#bp` / `#psb` / `#export` / `#header-hex` / `#define` 等 `#<ascii_ident>` 头指令。
fn is_hash_directive(t: &str) -> bool {
    let Some(rest) = t.strip_prefix('#') else { return false };
    let word = rest.split_ascii_whitespace().next().unwrap_or("");
    let bytes = word.as_bytes();
    bytes.first().is_some_and(u8::is_ascii_alphabetic) && bytes.iter().all(|&b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// 扫描 `text` 中的内联控制符，返回按起点递增、互不重叠的 UTF-8 字节范围列表。
#[must_use]
pub fn control_spans(text: &str) -> Vec<Range<usize>> {
    let bytes = text.as_bytes();
    if !bytes.iter().any(|&b| matches!(b, b'%' | b'#' | b'[' | b'{')) {
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut i = 0usize;
    let n = bytes.len();
    while i < n {
        let b = bytes[i];
        let matched = match b {
            b'%' => scan_percent(text, i),
            b'#' => scan_color(bytes, i),
            b'{' => scan_hex_brace(bytes, i),
            b'[' => scan_bracket_tag(text, i),
            _ => None,
        };
        if let Some(end) = matched
            && end > i
            && text.is_char_boundary(i)
            && text.is_char_boundary(end)
        {
            out.push(i..end);
            i = end;
        } else {
            let step = text.get(i..).and_then(|s| s.chars().next()).map_or(1, char::len_utf8);
            i += step;
        }
    }
    out
}

/// `%...;` 样式/字体/字号控制符（如 `%f源ノ角ゴシックB;`、`%fuser;`、`%150;`、`%;`）。
fn scan_percent(text: &str, start: usize) -> Option<usize> {
    let bytes = text.as_bytes();
    let next = *bytes.get(start + 1)?;
    if next == b';' {
        return Some(start + 2);
    }
    let valid_head = next.is_ascii_alphabetic() || next.is_ascii_digit() || matches!(next, b'+' | b'-');
    if !valid_head {
        return None;
    }
    // `%f...;` / `%t...;` 允许字体名里出现空格（如 `%fMS Gothic;`），其余控制符不允许空白以免误标普通百分比句子。
    let allow_space = matches!(next, b'f' | b'F' | b't' | b'T');
    let limit = (start + 64).min(bytes.len());
    let mut j = start + 2;
    while j < limit {
        let c = bytes[j];
        if c == b';' {
            return Some(j + 1);
        }
        if matches!(c, b'\n' | b'\r' | b'"' | b'\'' | b'{' | b'}' | b'[' | b']' | b'%') {
            return None;
        }
        if !allow_space && c.is_ascii_whitespace() {
            return None;
        }
        j += 1;
    }
    None
}

/// `#;` 或 `#RGB;` / `#RGBA;` / `#RRGGBB;` / `#AARRGGBB;` 颜色控制符。
fn scan_color(bytes: &[u8], start: usize) -> Option<usize> {
    let mut j = start + 1;
    let limit = (start + 10).min(bytes.len());
    while j < limit && bytes[j].is_ascii_hexdigit() {
        j += 1;
    }
    let hex_len = j - (start + 1);
    if matches!(hex_len, 0 | 3 | 4 | 6 | 8) && bytes.get(j) == Some(&b';') { Some(j + 1) } else { None }
}

/// `{\x0A}` / `{\x0D}` 十六进制控制字节占位符。
fn scan_hex_brace(bytes: &[u8], start: usize) -> Option<usize> {
    if bytes.get(start..start + 3) == Some(b"{\\x")
        && bytes.get(start + 3).is_some_and(u8::is_ascii_hexdigit)
        && bytes.get(start + 4).is_some_and(u8::is_ascii_hexdigit)
        && bytes.get(start + 5) == Some(&b'}')
    {
        Some(start + 6)
    } else {
        None
    }
}

/// 短控制标签 `[r]` / `[l]` / `[p]` / `[np]` / `[cm]` / `[wait time=100]` 或注音 `[漢字'かんじ]` / `[漢字|かんじ]`。
/// 严格排除引号、花括号、嵌套方括号、逗号与纯数字数组，避免误伤 PSB/JSON 语法。
fn scan_bracket_tag(text: &str, start: usize) -> Option<usize> {
    let bytes = text.as_bytes();
    let limit = (start + 48).min(bytes.len());
    let mut end = None;
    let mut has_ruby_sep = false;
    let mut j = start + 1;
    while j < limit {
        let c = bytes[j];
        if c == b']' {
            end = Some(j);
            break;
        }
        if matches!(c, b'\n' | b'\r' | b'"' | b'{' | b'}' | b'[' | b',') {
            return None;
        }
        if matches!(c, b'\'' | b'|') {
            has_ruby_sep = true;
        }
        j += 1;
    }
    let close = end?;
    let inner = text.get(start + 1..close)?;
    if inner.is_empty() {
        return None;
    }
    // 1) 注音写法 `[漢字'かんじ]` 或 `[漢字|かんじ]`（分隔符两侧均非空）。
    if has_ruby_sep {
        let sep = if inner.contains('\'') { '\'' } else { '|' };
        let (a, b) = inner.split_once(sep)?;
        if !a.is_empty() && !b.is_empty() && !a.contains(' ') {
            return Some(close + 1);
        }
        return None;
    }
    // 2) 短 ASCII 控制标签：如 `[r]`、`[l]`、`[p]`、`[np]`、`[cm]`、`[er]`、`[lr]`、`[wait time=200]`、`[ruby text=foo]`。
    let first = inner.as_bytes().first().copied()?;
    if !first.is_ascii_alphabetic() {
        return None;
    }
    let tag_name = inner.split_ascii_whitespace().next()?;
    if !tag_name.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_') {
        return None;
    }
    let known_short = matches!(tag_name, "r" | "l" | "p" | "np" | "cm" | "er" | "lr" | "hr" | "cr" | "br" | "wt" | "wait" | "ruby" | "font" | "resetfont");
    if known_short { Some(close + 1) } else { None }
}

#[cfg(test)]
mod tests {
    use super::control_spans;

    fn texts<'a>(s: &'a str, spans: &[std::ops::Range<usize>]) -> Vec<&'a str> {
        spans.iter().map(|r| &s[r.clone()]).collect()
    }

    #[test]
    fn highlights_inline_font_color_escape_and_tags() {
        let s = "「ひゃあァァァッ%f源ノ角ゴシックB;#80ff88c0;♥%fuser;#;、しぇいえき」";
        let sp = control_spans(s);
        assert_eq!(texts(s, &sp), vec!["%f源ノ角ゴシックB;", "#80ff88c0;", "%fuser;", "#;"]);

        let s2 = "第一行\\n第二行[r][漢字'かんじ]{\\x0A}%150;大字%r;[wait time=100][font size=24]";
        let sp2 = control_spans(s2);
        assert_eq!(texts(s2, &sp2), vec!["[r]", "[漢字'かんじ]", "{\\x0A}", "%150;", "%r;", "[wait time=100]", "[font size=24]"]);
    }

    #[test]
    fn ignores_json_psb_syntax_kag_commands_and_normal_prose() {
        assert!(control_spans("#psb v3 res=0 extra=0").is_empty());
        assert!(control_spans("  data: [\"bgm\", \"se\", 1, 2]").is_empty());
        assert!(control_spans("var v4 = v1.indexOf(\"\\n\") >= 0 ? \"\\r\\n\" : \"\\t\";").is_empty());
        assert!(control_spans("成功率 50% 以上; 结果正常").is_empty());
        assert!(control_spans("普通台词「こんにちは！」").is_empty());
        assert!(control_spans("[0]").is_empty());
        assert!(control_spans("[macro name=initbase]").is_empty());
        assert!(control_spans("[meswintype name=default page=both]").is_empty());
        assert!(control_spans("[history enabled=true]").is_empty());
    }

    #[test]
    fn classifies_tool_comments_game_comments_and_directives() {
        use super::{LineKind, line_kind};
        assert_eq!(line_kind("#! 贴图的位数：0 32 位；1 16 位"), LineKind::ToolComment);
        assert_eq!(line_kind("  //! ◇ 行是原文，只改 ◆ 行"), LineKind::ToolComment);
        assert_eq!(line_kind(";! vnab 反汇编：main"), LineKind::ToolComment);
        assert_eq!(line_kind("; 状態初期化用"), LineKind::Comment);
        assert_eq!(line_kind(";[meswinload page=both]"), LineKind::Comment);
        assert_eq!(line_kind("// 原脚本注释"), LineKind::Comment);
        assert_eq!(line_kind("# 普通注释"), LineKind::Comment);
        assert_eq!(line_kind("#中文注释"), LineKind::Comment);
        assert_eq!(line_kind("#encoding cp932"), LineKind::Directive);
        assert_eq!(line_kind("#v1"), LineKind::Directive);
        assert_eq!(line_kind("#bp"), LineKind::Directive);
        assert_eq!(line_kind("#psb v3 res=0 extra=0"), LineKind::Directive);
        assert_eq!(line_kind("#header-hex 0011"), LineKind::Directive);
        assert_eq!(line_kind("#80ff88c0;台词"), LineKind::Normal);
        assert_eq!(line_kind("#;重置颜色"), LineKind::Normal);
        assert_eq!(line_kind("texture_16bit = 0"), LineKind::Normal);
    }
}
