//! 仅用于显示与排版的制表符展开与双向字节偏移映射：
//!
//! GPUI（Windows DirectWrite）不会给 `\t` 分配制表位宽度（渲染为 0px）。
//! 本模块在不改动原始文本、复制内容与落盘字节的前提下，按 `TAB_COLS = 4` 将 `\t` 展开为空格供排版与绘制，
//! 并提供原字节偏移 ↔ 展开后字节偏移的双向映射，确保阅读 / 差异 / 表格 / 树 / 编辑视图的缩进、
//! 对齐辅助线、鼠标命中、选区高亮、光标定位与 IME 候选窗坐标全部保持精确。

use std::ops::Range;

use gpui::{App, Pixels, Point, ShapedLine, SharedString, Window};

use super::wrap;

/// 制表符视觉列宽（与 `structure::TAB_COLS` / `wrap::TAB_COLS` 一致）。
pub const TAB_COLS: usize = super::structure::TAB_COLS;

/// 计算单行展开制表符后的视觉列宽（ASCII 无 Tab 走 O(1) 快速路径）。
#[inline]
#[must_use]
pub fn visual_width(text: &str) -> usize {
    if text.is_ascii() && !text.as_bytes().iter().any(|&b| b == b'\t' || b == b'\r') {
        return text.len();
    }
    let mut col = 0usize;
    for c in text.chars() {
        col += wrap::char_cols(c, col);
    }
    col
}

/// 单处制表符在原串与展开串中的字节位置。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct TabSpan {
    /// 原串中 `\t` 所在的 UTF-8 字节偏移（原长度恒为 1）。
    raw: usize,
    /// 展开串中对应空格段的起始字节偏移。
    disp_start: usize,
    /// 展开串中对应空格段的结束字节偏移（`disp_end - disp_start` 为 1..=TAB_COLS）。
    disp_end: usize,
}

/// 经 4 列制表位展开后的显示文本与双向字节映射。
#[derive(Debug, Clone)]
pub struct ExpandedLine {
    pub text: SharedString,
    raw_len: usize,
    tabs: Vec<TabSpan>,
}

impl ExpandedLine {
    /// 将原始行按 4 列制表位展开（不含 `\t` 时零扫描直接复用原串）。
    #[must_use]
    pub fn from_owned(raw: String) -> Self {
        let raw_len = raw.len();
        if !raw.as_bytes().iter().any(|&b| b == b'\t' || b == b'\r') {
            return Self { text: SharedString::from(raw), raw_len, tabs: Vec::new() };
        }
        Self::expand_str(&raw)
    }

    /// 从借用切片展开（不含 `\t` 时只做一次复制生成 `SharedString`）。
    #[must_use]
    pub fn new(raw: &str) -> Self {
        if !raw.as_bytes().iter().any(|&b| b == b'\t' || b == b'\r') {
            return Self { text: SharedString::from(raw.to_owned()), raw_len: raw.len(), tabs: Vec::new() };
        }
        Self::expand_str(raw)
    }

    /// 从 `SharedString` 展开（不含 `\t` 时零分配直接克隆引用计数）。
    #[must_use]
    pub fn from_shared(raw: &SharedString) -> Self {
        if !raw.as_bytes().iter().any(|&b| b == b'\t' || b == b'\r') {
            return Self { text: raw.clone(), raw_len: raw.len(), tabs: Vec::new() };
        }
        Self::expand_str(raw.as_ref())
    }

    fn expand_str(raw: &str) -> Self {
        let mut out = String::with_capacity(raw.len() + 16);
        let mut tabs = Vec::new();
        let mut col = 0usize;
        for (i, c) in raw.char_indices() {
            if c == '\t' {
                let n = TAB_COLS - (col % TAB_COLS);
                let disp_start = out.len();
                for _ in 0..n {
                    out.push(' ');
                }
                tabs.push(TabSpan { raw: i, disp_start, disp_end: out.len() });
                col += n;
            } else if c == '\r' {
                // 孤立 CR 在 Windows DirectWrite 中会推进被忽略的 baselineoriginy 导致叠字；按 1:1 映射显示为空格，原始字节保持不变。
                out.push(' ');
                col += 1;
            } else {
                out.push(c);
                col += wrap::char_cols(c, col);
            }
        }
        Self { text: SharedString::from(out), raw_len: raw.len(), tabs }
    }

    /// 展开后前导纯空格的字节长度（1 字节 = 1 视觉列，供缩进辅助线按列号直接索引）。
    #[must_use]
    pub fn leading_spaces(&self) -> usize {
        self.text.as_bytes().iter().take_while(|&&b| b == b' ').count()
    }

    /// 原字节偏移 → 展开后字节偏移（Tab 起点映射到展开空格起点，Tab 之后映射到空格之后）。
    #[must_use]
    pub fn raw_to_disp(&self, raw_idx: usize) -> usize {
        let raw_idx = raw_idx.min(self.raw_len);
        if self.tabs.is_empty() {
            return raw_idx;
        }
        let mut delta = 0usize;
        for t in &self.tabs {
            if t.raw < raw_idx {
                delta += (t.disp_end - t.disp_start) - 1;
            } else {
                break;
            }
        }
        (raw_idx + delta).min(self.text.len())
    }

    /// 展开后字节偏移 → 原字节偏移（落在 Tab 展开空格内部时按中点吸附到前/后边界）。
    #[must_use]
    pub fn disp_to_raw(&self, disp_idx: usize) -> usize {
        let disp_idx = disp_idx.min(self.text.len());
        if self.tabs.is_empty() {
            return disp_idx;
        }
        let mut delta = 0usize;
        for t in &self.tabs {
            if disp_idx <= t.disp_start {
                break;
            }
            if disp_idx < t.disp_end {
                let left = disp_idx - t.disp_start;
                let right = t.disp_end - disp_idx;
                return if left <= right { t.raw } else { t.raw + 1 };
            }
            delta += (t.disp_end - t.disp_start) - 1;
        }
        disp_idx.saturating_sub(delta).min(self.raw_len)
    }

    /// 将原字节区间映射到展开后的字节区间。
    #[must_use]
    pub fn map_range(&self, r: Range<usize>) -> Range<usize> {
        let s = self.raw_to_disp(r.start);
        let e = self.raw_to_disp(r.end).max(s);
        s..e
    }
}

/// 将 `ShapedLine` 与其制表符展开映射打包，确保所有像素坐标 ↔ 原始字节偏移换算都自动对齐 4 列制表位。
#[derive(Clone)]
pub struct ExpandedShaped {
    pub shaped: ShapedLine,
    pub exp: ExpandedLine,
}

impl ExpandedShaped {
    #[inline]
    #[must_use]
    pub fn width(&self) -> Pixels {
        self.shaped.width
    }

    /// 原始 UTF-8 字节偏移对应的像素 X 坐标。
    #[inline]
    #[must_use]
    pub fn x_for_raw(&self, raw_idx: usize) -> Pixels {
        self.shaped.x_for_index(self.exp.raw_to_disp(raw_idx))
    }

    /// 展开后视觉列（前导空格内 `cols < leading_spaces()`）对应的精确像素 X 坐标。
    #[inline]
    #[must_use]
    pub fn x_for_leading_col(&self, cols: usize) -> Pixels {
        self.shaped.x_for_index(cols.min(self.exp.text.len()))
    }

    /// 局部像素 X 坐标对应的最近原始字节偏移。
    #[inline]
    #[must_use]
    pub fn raw_for_x(&self, x: Pixels) -> usize {
        self.exp.disp_to_raw(self.shaped.closest_index_for_x(x))
    }

    /// 局部像素 X 坐标精确命中的原始字节偏移（供 IME `character_index_for_point` 使用）。
    #[inline]
    #[must_use]
    pub fn raw_index_for_x(&self, x: Pixels) -> Option<usize> {
        self.shaped.index_for_x(x).map(|d| self.exp.disp_to_raw(d))
    }

    pub fn paint(&self, origin: Point<Pixels>, line_height: Pixels, window: &mut Window, cx: &mut App) -> gpui::Result<()> {
        self.shaped.paint(origin, line_height, window, cx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expands_tabs_to_4_col_stops_and_roundtrips_offsets() {
        let raw = "\t\tvar v0 = 1;";
        let exp = ExpandedLine::new(raw);
        assert_eq!(exp.text.as_ref(), "        var v0 = 1;");
        assert_eq!(exp.leading_spaces(), 8);
        assert_eq!(exp.raw_to_disp(0), 0);
        assert_eq!(exp.raw_to_disp(1), 4);
        assert_eq!(exp.raw_to_disp(2), 8);
        assert_eq!(exp.raw_to_disp(raw.len()), exp.text.len());
        assert_eq!(exp.disp_to_raw(0), 0);
        assert_eq!(exp.disp_to_raw(1), 0);
        assert_eq!(exp.disp_to_raw(2), 0);
        assert_eq!(exp.disp_to_raw(3), 1);
        assert_eq!(exp.disp_to_raw(4), 1);
        assert_eq!(exp.disp_to_raw(8), 2);
        assert_eq!(exp.disp_to_raw(exp.text.len()), raw.len());
        assert_eq!(exp.map_range(0..2), 0..8);
        assert_eq!(exp.map_range(2..5), 8..11);
    }

    #[test]
    fn mixed_spaces_cjk_and_midline_tabs_align_correctly() {
        // "  \t" -> 2 spaces + 2 spaces = 4 cols; "ab\tc" -> "ab  c"; "中\tx" -> CJK(2) + 2 spaces = 4 cols
        let e1 = ExpandedLine::new("  \tx");
        assert_eq!(e1.text.as_ref(), "    x");
        assert_eq!(e1.leading_spaces(), 4);
        assert_eq!(e1.raw_to_disp(2), 2);
        assert_eq!(e1.raw_to_disp(3), 4);
        assert_eq!(visual_width("  \tx"), 5);

        let e2 = ExpandedLine::new("中\tx");
        assert_eq!(e2.text.as_ref(), "中  x");
        assert_eq!(e2.raw_to_disp(3), 3);
        assert_eq!(e2.raw_to_disp(4), 5);
        assert_eq!(e2.disp_to_raw(5), 4);
        assert_eq!(visual_width("中\tx"), 5);
    }

    #[test]
    fn fast_path_without_tabs_is_identity() {
        let raw = "function foo() {";
        let exp = ExpandedLine::new(raw);
        assert_eq!(exp.text.as_ref(), raw);
        assert_eq!(exp.raw_to_disp(9), 9);
        assert_eq!(exp.disp_to_raw(9), 9);
        assert_eq!(visual_width(raw), raw.len());
    }

    #[test]
    fn lone_cr_renders_as_single_space_preserving_byte_offsets() {
        let raw = "ab\r\tcd";
        let exp = ExpandedLine::new(raw);
        assert_eq!(exp.text.as_ref(), "ab  cd");
        assert_eq!(exp.raw_to_disp(2), 2);
        assert_eq!(exp.raw_to_disp(3), 3);
        assert_eq!(exp.raw_to_disp(4), 4);
        assert_eq!(exp.disp_to_raw(4), 4);
    }
}
