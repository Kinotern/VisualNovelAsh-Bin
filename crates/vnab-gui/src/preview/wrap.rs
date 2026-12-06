//! 纯逻辑视觉软换行（Word Wrap）切分器：
//!
//! 只把超长的单行按当前视口 / 列宽切成多段视觉子切片（`Range<usize>` 严格覆盖 `0..text.len()`），
//! 不增删或改写任何实际换行符；短行走 O(1) 快速路径零扫描直出。

use std::ops::Range;

/// 制表符视觉列宽（与 `structure::TAB_COLS` 一致）。
const TAB_COLS: usize = 4;

/// 单个 Unicode 字符在当前视觉列 `col` 处的显示宽度（ASCII = 1，Tab 对齐到 4 列倍位，全角/CJK = 2）。
#[inline]
#[must_use]
pub fn char_cols(c: char, col: usize) -> usize {
    if c == '\t' {
        TAB_COLS - (col % TAB_COLS)
    } else if c.is_ascii() {
        1
    } else {
        let mut buf = [0u8; 4];
        vnab_core::text::grapheme_width(c.encode_utf8(&mut buf))
    }
}

/// 可用像素宽换算为安全视觉列数（保守下取整，确保折行结果绝不溢出右边界）。
#[inline]
#[must_use]
pub fn cols_for_px(avail_px: f32, char_w: f32) -> usize {
    cols_for_px_min(avail_px, char_w, 8)
}

/// 可用像素宽换算为安全视觉列数，允许调用方指定下限（如窄表格列可下探至 4 列）。
#[inline]
#[must_use]
pub fn cols_for_px_min(avail_px: f32, char_w: f32, min_cols: usize) -> usize {
    let min_cols = min_cols.max(4);
    if !avail_px.is_finite() || avail_px <= 0.0 || char_w <= 0.0 {
        return min_cols;
    }
    ((avail_px / char_w).floor() as usize).max(min_cols)
}

/// 计算单行按 `max_cols` 软换行后占用的视觉行数（短行走 O(1) 零分配快路径）。
#[inline]
#[must_use]
pub fn wrap_count(text: &str, max_cols: usize) -> usize {
    let max_cols = max_cols.max(4);
    if text.len() <= max_cols && !text.as_bytes().contains(&b'\t') {
        return 1;
    }
    wrap_ranges(text, max_cols).len()
}

#[inline]
fn is_soft_break(c: char) -> bool {
    matches!(c, ' ' | '\t' | '、' | '。' | '，' | ',' | ';' | ')' | ']' | '}' | '」' | '』' | '！' | '？' | '!' | '?')
}

/// 将单行 `text` 按视觉最大列宽 `max_cols` 切分为连续无缝的 UTF-8 字节范围。
///
/// 保证：
/// - 空串返回 `[0..0]`；
/// - 非空串的切片头尾严格相连覆盖 `0..text.len()`，且所有端点位于合法 UTF-8 字符边界。
#[must_use]
pub fn wrap_ranges(text: &str, max_cols: usize) -> Vec<Range<usize>> {
    let max_cols = max_cols.max(4);
    if text.is_empty() {
        return std::iter::once(0..0).collect();
    }
    // 数学上不含 Tab 的任何 UTF-8 字符均有 visual_cols <= utf8_bytes，故 len <= max_cols 必占 1 行（O(1) 快速路径）。
    if text.len() <= max_cols && !text.as_bytes().contains(&b'\t') {
        return std::iter::once(0..text.len()).collect();
    }
    let mut out = Vec::new();
    let mut slice_start = 0usize;
    let mut cols = 0usize;
    let mut last_break: Option<usize> = None;
    let mut visual_col = 0usize;
    for (i, c) in text.char_indices() {
        let w = char_cols(c, visual_col);
        if cols > 0 && cols + w > max_cols {
            let cut = match last_break {
                Some(b) if b > slice_start => b,
                _ => i,
            };
            out.push(slice_start..cut);
            slice_start = cut;
            // 重算结转到下一行开头的剩余片段列宽。
            cols = 0;
            visual_col = 0;
            last_break = None;
            if cut < i {
                for (ci, ch) in text.get(cut..i).unwrap_or_default().char_indices() {
                    let cw = char_cols(ch, visual_col);
                    cols += cw;
                    visual_col += cw;
                    if cols * 2 >= max_cols && is_soft_break(ch) {
                        last_break = Some(cut + ci + ch.len_utf8());
                    }
                }
            }
            let nw = char_cols(c, visual_col);
            cols += nw;
            visual_col += nw;
            if cols * 2 >= max_cols && is_soft_break(c) {
                last_break = Some(i + c.len_utf8());
            }
        } else {
            cols += w;
            visual_col += w;
            if cols * 2 >= max_cols && is_soft_break(c) {
                last_break = Some(i + c.len_utf8());
            }
        }
    }
    if slice_start < text.len() {
        out.push(slice_start..text.len());
    }
    if out.is_empty() {
        out.push(0..text.len());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::{cols_for_px, wrap_ranges};

    #[test]
    fn empty_and_short_lines_take_fast_path() {
        assert_eq!(wrap_ranges("", 40).as_slice(), std::slice::from_ref(&(0..0)));
        assert_eq!(wrap_ranges("hello", 40).as_slice(), std::slice::from_ref(&(0..5)));
        assert_eq!(wrap_ranges("日本語", 40).as_slice(), std::slice::from_ref(&(0.."日本語".len())));
    }

    #[test]
    fn wraps_long_cjk_and_ascii_losslessly_on_char_boundaries() {
        let s = "「ひゃあァァァッ%f源ノ角ゴシックB;#80ff88c0;♥%fuser;#;、しぇいえきドバドバじゃらししゃれれ、おマンコイグッ」";
        let ranges = wrap_ranges(s, 24);
        assert!(ranges.len() >= 3, "expected multiple visual rows, got {ranges:?}");
        let mut cursor = 0usize;
        let mut rejoined = String::new();
        for r in &ranges {
            assert_eq!(r.start, cursor);
            assert!(r.end > r.start);
            assert!(s.is_char_boundary(r.start) && s.is_char_boundary(r.end));
            rejoined.push_str(&s[r.clone()]);
            cursor = r.end;
        }
        assert_eq!(cursor, s.len());
        assert_eq!(rejoined, s, "soft-wrap must preserve every byte without inserting newlines");
    }

    #[test]
    fn prefers_soft_word_boundaries_and_handles_tabs() {
        let s = "alpha beta gamma delta epsilon";
        let ranges = wrap_ranges(s, 14);
        let pieces: Vec<&str> = ranges.iter().map(|r| &s[r.clone()]).collect();
        assert_eq!(pieces, vec!["alpha beta ", "gamma delta ", "epsilon"]);

        let tabbed = "\t\t\tabcdef";
        let tr = wrap_ranges(tabbed, 8);
        assert!(tr.len() >= 2);
        assert_eq!(tr.iter().map(|r| &tabbed[r.clone()]).collect::<String>(), tabbed);
        assert_eq!(cols_for_px(320.0, 8.0), 40);
        assert_eq!(cols_for_px(10.0, 8.0), 8);
    }
}
