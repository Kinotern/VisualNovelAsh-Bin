//! 按 Unicode 字素边界处理宽度的显示辅助函数。

use unicode_segmentation::UnicodeSegmentation;

/// 单个字素的显示宽度：宽字符（CJK、全角、emoji）计 2 列，其余计 1 列。
#[must_use]
pub fn grapheme_width(g: &str) -> usize {
    let Some(c) = g.chars().next() else { return 0 };
    let cp = u32::from(c);
    let wide = matches!(cp,
        0x1100..=0x115F | 0x2E80..=0x303E | 0x3041..=0x33FF | 0x3400..=0x4DBF | 0x4E00..=0x9FFF | 0xA000..=0xA4CF
        | 0xAC00..=0xD7A3 | 0xF900..=0xFAFF | 0xFE30..=0xFE4F | 0xFF00..=0xFF60 | 0xFFE0..=0xFFE6
        | 0x1F300..=0x1F64F | 0x1F900..=0x1F9FF | 0x20000..=0x3FFFD);
    if wide { 2 } else { 1 }
}

/// 字符串总显示宽度（各字素宽度之和）。
#[must_use]
pub fn width(s: &str) -> usize {
    if s.is_ascii() {
        // 纯 ASCII 下每个字节自成 1 列宽字素，仅按 UAX #29 GB3 规则将 `\r\n` 合并为单个字素。
        let bytes = s.as_bytes();
        let mut crlf = 0usize;
        for i in memchr::memchr_iter(b'\r', bytes) {
            if bytes.get(i + 1) == Some(&b'\n') {
                crlf += 1;
            }
        }
        return bytes.len() - crlf;
    }
    s.graphemes(true).map(grapheme_width).sum()
}

/// 按字素边界将 `s` 截断至最多 `max` 显示列，发生截断时在末尾追加 `…`。
#[must_use]
pub fn truncate(s: &str, max: usize) -> String {
    if width(s) <= max {
        return s.to_owned();
    }
    let budget = max.saturating_sub(1);
    let mut used = 0;
    let mut out = String::new();
    for g in s.graphemes(true) {
        let w = grapheme_width(g);
        if used + w > budget {
            break;
        }
        used += w;
        out.push_str(g);
    }
    out.push('…');
    out
}

/// 保留 `s` 的末尾以适配 `max` 列（用于路径展示），发生截断时在开头添加 `…`。
#[must_use]
pub fn truncate_start(s: &str, max: usize) -> String {
    if width(s) <= max {
        return s.to_owned();
    }
    let budget = max.saturating_sub(1);
    let mut used = 0;
    let mut kept: Vec<&str> = Vec::new();
    for g in s.graphemes(true).rev() {
        let w = grapheme_width(g);
        if used + w > budget {
            break;
        }
        used += w;
        kept.push(g);
    }
    let mut out = String::from("…");
    out.extend(kept.into_iter().rev());
    out
}

/// 保留 `s` 的首尾以适配 `max` 列并在中间插入 `…`（用于首尾均关键的路径），
/// 末尾分配较大的一半宽度。
#[must_use]
pub fn truncate_middle(s: &str, max: usize) -> String {
    if width(s) <= max {
        return s.to_owned();
    }
    let budget = max.saturating_sub(1);
    let tail_cols = budget - budget / 2;
    let end = truncate_start(s, tail_cols + 1);
    let end = end.strip_prefix('…').unwrap_or(&end).to_owned();
    let head = truncate(s, budget.saturating_sub(width(&end)) + 1);
    let head = head.strip_suffix('…').unwrap_or(&head).to_owned();
    format!("{head}…{end}")
}

/// 右侧补空格至 `w` 显示列。
#[must_use]
pub fn pad(s: &str, w: usize) -> String {
    let n = width(s);
    if n >= w { s.to_owned() } else { format!("{s}{}", " ".repeat(w - n)) }
}

/// 判断一行是否为 `vnab` 工具自动生成的程序注释（`#!` / `//!` / `;!` 开头，允许前导空白与 UTF-8 BOM）。
///
/// 工具注释只作阅读辅助，与游戏原脚本注释区分；在编辑器里只读受保护，且不计入修改与统计范畴。
#[must_use]
pub fn is_tool_comment(line: &str) -> bool {
    let t = line.trim_start_matches('\u{FEFF}').trim_start();
    t.starts_with("#!") || t.starts_with("//!") || t.starts_with(";!")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_graphemes_whole() {
        // "e" 加组合重音符不可拆开；家庭 emoji 整体视为单个字素。
        assert_eq!(truncate("e\u{301}e\u{301}e\u{301}", 2), "e\u{301}…");
        assert_eq!(truncate("👨‍👩‍👧abc", 3), "👨‍👩‍👧…");
        assert_eq!(truncate("立ち絵ファイル", 7), "立ち絵…");
        assert_eq!(truncate("short", 10), "short");
        assert_eq!(truncate_start("abcdef", 4), "…def");
        assert_eq!(truncate_middle("abcdefghij", 7), "abc…hij");
        assert_eq!(truncate_middle("abcdefghij", 6), "ab…hij");
        assert_eq!(truncate_middle("abc", 6), "abc");
        let p = truncate_middle(r"D:\Games\立ち絵\05#sample_project", 20);
        assert!(width(&p) <= 20 && p.ends_with("_project"), "{p}");
    }

    #[test]
    fn ascii_fast_path_matches_grapheme_width() {
        let slow = |s: &str| s.graphemes(true).map(grapheme_width).sum::<usize>();
        for sample in ["", "hello world", "\t\n\r", "a\r\nb\r\n", "\r\r\n\n\r", "\x00\x1f\x7f", "abc\tdef 123!@#"] {
            assert_eq!(width(sample), slow(sample), "{sample:?}");
        }
        // 穷举验证所有 2 字节 ASCII 组合与 Unicode 字素切分结果一致。
        for a in 0u8..=0x7F {
            for b in 0u8..=0x7F {
                let bytes = [a, b];
                let s = std::str::from_utf8(&bytes).unwrap();
                assert_eq!(width(s), slow(s), "pair ({a:#04x}, {b:#04x})");
            }
        }
    }
}
