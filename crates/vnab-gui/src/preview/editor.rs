//! `Mode::Edit` 使用的 VS Code 风格自由多行代码编辑器：
//!
//! - [`EditorDoc`]：无 GPUI 依赖的纯文档引擎，保证 UTF-8 字符边界安全，支持多行选区、基线 `origin` 追踪
//!   （驱动 `changed_count`、行号槽绿点、滚动条标记及 `Source::InPlace` 换行符保留）、智能 Home、自动缩进换行、
//!   `Tab`/`Shift+Tab` 多行缩进/反缩进、跨行按词导航及 600 ms 合并的 Undo/Redo（上限 256 步）。
//! - [`CodeEditor`]：基于 [`crate::scrollbar::list_marked_rc`] 的 60 fps 虚拟化 GPUI 实体，提供 O(line_len)
//!   [`EntityInputHandler`]（兼容 Windows CJK IME 组合与光标锚定候选窗）、`ShapedLine::closest_index_for_x`
//!   精确命中测试、边缘自动滚动拖选、双/三击选区、固定行号槽与统一右键菜单。

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui::{
    AnyElement, App, Bounds, ClipboardItem, Context, CursorStyle, DispatchPhase, Element, ElementId, ElementInputHandler, Entity, EntityInputHandler,
    EventEmitter, FocusHandle, Focusable, GlobalElementId, IntoElement, KeyBinding, LayoutId, ListHorizontalSizingBehavior, MouseButton, MouseDownEvent,
    MouseMoveEvent, MouseUpEvent, Pixels, Point, ScrollStrategy, SharedString, Style, TextRun, UTF16Selection, UnderlineStyle, UniformListScrollHandle, Window,
    actions, div, fill, font, point, prelude::*, px, rgb, rgba, size,
};
use unicode_segmentation::UnicodeSegmentation as _;

use super::markup;
use super::structure::{self, Structure};
use super::syntax::{self, SyntaxKind, SyntaxLang};
use super::tabs::{self, ExpandedLine, ExpandedShaped};
use super::wrap;
use crate::input::{next_word_boundary, prev_word_boundary, word_range_at};
use crate::scrollbar::Mark;
use crate::theme::{self, *};

const ROW: f32 = 20.0;
const PAD: f32 = 8.0;
const FONT: f32 = 12.5;
const CHAR_W: f32 = 7.6;
const FOLD_W: f32 = 14.0;
const UNDO_CAP: usize = 256;
const COALESCE_MS: u64 = 600;

actions!(
    code_editor,
    [
        Left,
        Right,
        Up,
        Down,
        SelectLeft,
        SelectRight,
        SelectUp,
        SelectDown,
        WordLeft,
        WordRight,
        SelectWordLeft,
        SelectWordRight,
        Home,
        End,
        SelectHome,
        SelectEnd,
        DocStart,
        DocEnd,
        SelectDocStart,
        SelectDocEnd,
        PageUp,
        PageDown,
        SelectPageUp,
        SelectPageDown,
        Backspace,
        Delete,
        BackspaceWord,
        DeleteWord,
        Enter,
        ShiftEnter,
        Tab,
        Outdent,
        SelectAll,
        Copy,
        Cut,
        Paste,
        Undo,
        Redo,
        Escape
    ]
);

/// 注册 `CodeEditor` 键上下文快捷键；有意省略 `ctrl-s` 与 `ctrl-f` 以便冒泡给 `Browser` 统一处理。
pub fn bind_keys(cx: &mut App) {
    let c = Some("CodeEditor");
    cx.bind_keys([
        KeyBinding::new("left", Left, c),
        KeyBinding::new("right", Right, c),
        KeyBinding::new("up", Up, c),
        KeyBinding::new("down", Down, c),
        KeyBinding::new("shift-left", SelectLeft, c),
        KeyBinding::new("shift-right", SelectRight, c),
        KeyBinding::new("shift-up", SelectUp, c),
        KeyBinding::new("shift-down", SelectDown, c),
        KeyBinding::new("ctrl-left", WordLeft, c),
        KeyBinding::new("ctrl-right", WordRight, c),
        KeyBinding::new("ctrl-shift-left", SelectWordLeft, c),
        KeyBinding::new("ctrl-shift-right", SelectWordRight, c),
        KeyBinding::new("home", Home, c),
        KeyBinding::new("end", End, c),
        KeyBinding::new("shift-home", SelectHome, c),
        KeyBinding::new("shift-end", SelectEnd, c),
        KeyBinding::new("ctrl-home", DocStart, c),
        KeyBinding::new("ctrl-end", DocEnd, c),
        KeyBinding::new("ctrl-shift-home", SelectDocStart, c),
        KeyBinding::new("ctrl-shift-end", SelectDocEnd, c),
        KeyBinding::new("pageup", PageUp, c),
        KeyBinding::new("pagedown", PageDown, c),
        KeyBinding::new("shift-pageup", SelectPageUp, c),
        KeyBinding::new("shift-pagedown", SelectPageDown, c),
        KeyBinding::new("backspace", Backspace, c),
        KeyBinding::new("delete", Delete, c),
        KeyBinding::new("ctrl-backspace", BackspaceWord, c),
        KeyBinding::new("ctrl-delete", DeleteWord, c),
        KeyBinding::new("enter", Enter, c),
        KeyBinding::new("shift-enter", ShiftEnter, c),
        KeyBinding::new("tab", Tab, c),
        KeyBinding::new("shift-tab", Outdent, c),
        KeyBinding::new("ctrl-a", SelectAll, c),
        KeyBinding::new("ctrl-c", Copy, c),
        KeyBinding::new("ctrl-x", Cut, c),
        KeyBinding::new("ctrl-v", Paste, c),
        KeyBinding::new("ctrl-z", Undo, c),
        KeyBinding::new("ctrl-y", Redo, c),
        KeyBinding::new("ctrl-shift-z", Redo, c),
        KeyBinding::new("escape", Escape, c),
    ]);
}

/// [`CodeEditor`] 向宿主浏览器/预览区发出的事件。
#[derive(Debug, Clone)]
pub enum EditorEvent {
    Changed,
    Interacted,
    ContextMenu(Point<Pixels>),
}

// ---------------------------------------------------------------------- 纯辅助函数

/// 将字节索引向下对齐到 `s` 中最近的有效 UTF-8 字符边界。
#[must_use]
fn floor_char(s: &str, idx: usize) -> usize {
    s.floor_char_boundary(idx)
}

fn utf16_to_utf8(s: &str, utf16: usize) -> usize {
    let mut u8_off = 0;
    let mut u16_off = 0;
    for ch in s.chars() {
        if u16_off >= utf16 {
            break;
        }
        u16_off += ch.len_utf16();
        u8_off += ch.len_utf8();
    }
    u8_off
}

fn utf8_to_utf16(s: &str, utf8: usize) -> usize {
    let mut u8_off = 0;
    let mut u16_off = 0;
    for ch in s.chars() {
        if u8_off >= utf8 {
            break;
        }
        u8_off += ch.len_utf8();
        u16_off += ch.len_utf16();
    }
    u16_off
}

fn range_from_utf16(s: &str, r: &Range<usize>) -> Range<usize> {
    let a = floor_char(s, utf16_to_utf8(s, r.start));
    let b = floor_char(s, utf16_to_utf8(s, r.end));
    if a <= b { a..b } else { b..a }
}

fn range_to_utf16(s: &str, r: &Range<usize>) -> Range<usize> {
    let a = utf8_to_utf16(s, floor_char(s, r.start));
    let b = utf8_to_utf16(s, floor_char(s, r.end));
    if a <= b { a..b } else { b..a }
}

fn prev_grapheme(s: &str, offset: usize) -> usize {
    let off = floor_char(s, offset);
    s.grapheme_indices(true).rev().find_map(|(i, _)| (i < off).then_some(i)).unwrap_or(0)
}

fn next_grapheme(s: &str, offset: usize) -> usize {
    let off = floor_char(s, offset);
    s.grapheme_indices(true).find_map(|(i, _)| (i > off).then_some(i)).unwrap_or(s.len())
}

/// 将 `\r\n` 与单独的 `\r` 统一规范化为 `\n`。
fn normalize_newlines(text: &str) -> String {
    if !text.contains('\r') {
        return text.to_owned();
    }
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\r' {
            if chars.peek() == Some(&'\n') {
                let _ = chars.next();
            }
            out.push('\n');
        } else {
            out.push(c);
        }
    }
    out
}

/// 计算视觉列宽（从 1 开始，Tab 按 4 列对齐）。
#[cfg(test)]
fn visual_col(line: &str, byte_col: usize) -> usize {
    let col = floor_char(line, byte_col);
    let mut w = 0usize;
    for ch in line[..col].chars() {
        if ch == '\t' {
            w = (w / 4 + 1) * 4;
        } else {
            w += vnab_core::text::width(&ch.to_string()).max(1);
        }
    }
    w
}

/// 查找 `line` 中视觉列最接近 `target` 的字节偏移。
#[cfg(test)]
fn col_for_visual(line: &str, target: usize) -> usize {
    let mut w = 0usize;
    let mut best_col = 0usize;
    let mut best_diff = target;
    for (i, ch) in line.char_indices() {
        let step = if ch == '\t' { (w / 4 + 1) * 4 - w } else { vnab_core::text::width(&ch.to_string()).max(1) };
        let next_w = w + step;
        let next_col = i + ch.len_utf8();
        let diff = next_w.abs_diff(target);
        if diff <= best_diff {
            best_diff = diff;
            best_col = next_col;
        }
        w = next_w;
        if w > target + 2 {
            break;
        }
    }
    best_col
}

// ---------------------------------------------------------------------- EditorDoc（纯文档引擎）

/// [`EditorDoc`] 内的光标/选区端点：0 基行号与行内 UTF-8 字节偏移。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Default)]
pub struct DocPos {
    pub line: usize,
    pub col: usize,
}

/// 用于 600 ms Undo 合并分组的编辑操作类型。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EditKind {
    InsertChar,
    Backspace,
    Delete,
    Other,
}

#[derive(Debug, Clone)]
struct EditOp {
    start: DocPos,
    old_end: DocPos,
    old_text: String,
    old_origins: Vec<Option<usize>>,
    new_end: DocPos,
    new_text: String,
    new_origins: Vec<Option<usize>>,
    before_anchor: DocPos,
    before_head: DocPos,
    after_anchor: DocPos,
    after_head: DocPos,
    kind: EditKind,
    time: Instant,
}

/// 可单元测试的纯多行文档状态，含基线 `origin` 追踪与时间窗合并 Undo/Redo。
pub struct EditorDoc {
    lines: Vec<String>,
    base: Vec<String>,
    origin: Vec<Option<usize>>,
    base_was_empty: bool,
    pub anchor: DocPos,
    pub head: DocPos,
    pub preferred_col_x: Option<f32>,
    undo: Vec<EditOp>,
    redo: Vec<EditOp>,
    rev: u64,
    cached_changed: usize,
}

impl EditorDoc {
    #[must_use]
    pub fn new(init_lines: Vec<String>, base: Vec<String>, mut origin: Vec<Option<usize>>) -> Self {
        let base_was_empty = base.is_empty();
        let lines = if init_lines.is_empty() {
            origin = vec![None];
            vec![String::new()]
        } else {
            origin.resize(init_lines.len(), None);
            init_lines
        };
        let mut doc = Self {
            lines,
            base,
            origin,
            base_was_empty,
            anchor: DocPos::default(),
            head: DocPos::default(),
            preferred_col_x: None,
            undo: Vec::new(),
            redo: Vec::new(),
            rev: 0,
            cached_changed: 0,
        };
        doc.recompute_changed();
        doc
    }

    #[must_use]
    pub fn lines(&self) -> &[String] {
        &self.lines
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.lines.len()
    }

    #[must_use]
    pub fn line(&self, idx: usize) -> &str {
        self.lines.get(idx).map_or("", String::as_str)
    }

    #[must_use]
    pub fn rev(&self) -> u64 {
        self.rev
    }

    #[must_use]
    pub fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }

    #[must_use]
    pub fn can_redo(&self) -> bool {
        !self.redo.is_empty()
    }

    #[must_use]
    pub fn changed_count(&self) -> usize {
        self.cached_changed
    }

    #[must_use]
    pub fn is_dirty(&self) -> bool {
        self.cached_changed > 0
    }

    /// 判断文档是否为未修改的空文件（`base` 为空且仅含单个占位空行）。
    fn is_untouched_empty(&self) -> bool {
        self.base_was_empty && self.lines.len() == 1 && self.lines.first().is_some_and(String::is_empty) && self.origin.first() == Some(&None)
    }

    /// 导出 `(lines, origin)` 回写 `Preview`（`base` 为空时保持空文件语义）。
    #[must_use]
    pub fn export_lines_and_origin(&self) -> (Vec<String>, Vec<Option<usize>>) {
        if self.is_untouched_empty() { (Vec::new(), Vec::new()) } else { (self.lines.clone(), self.origin.clone()) }
    }

    /// 当前行是否为受保护的程序注释行（源自原始 `base` 的 `#!`/`//!`/`;!` 行，不可编辑/删除/合并）。
    #[must_use]
    pub fn is_line_protected(&self, line: usize) -> bool {
        self.origin.get(line).copied().flatten().and_then(|o| self.base.get(o)).is_some_and(|s| vnab_core::text::is_tool_comment(s))
    }

    /// 给定位置区间覆盖的行是否包含受保护的程序注释行。
    #[must_use]
    pub fn range_touches_protected(&self, start: DocPos, end: DocPos) -> bool {
        let a = self.clamp_pos(start);
        let b = self.clamp_pos(end);
        let (a, b) = if a <= b { (a, b) } else { (b, a) };
        (a.line..=b.line).any(|l| self.is_line_protected(l))
    }

    /// 当前选区（或光标所在行）是否落入受保护的程序注释行。
    #[must_use]
    pub fn selection_touches_protected(&self) -> bool {
        let (a, b) = self.selection();
        self.range_touches_protected(a, b)
    }

    #[must_use]
    pub fn is_line_modified(&self, line: usize) -> bool {
        if self.is_untouched_empty() || self.is_line_protected(line) {
            return false;
        }
        if self.lines.get(line).is_some_and(|s| vnab_core::text::is_tool_comment(s)) {
            return false;
        }
        self.origin.get(line).is_some_and(|o| o.is_none_or(|idx| self.base.get(idx) != self.lines.get(line)))
    }

    /// 使用紧凑布尔表以 O(N) 重算 `cached_changed`（无 `HashSet` 开销），
    /// 并排除 `vnab` 工具注释行（`#!` / `//!` / `;!`）。
    fn recompute_changed(&mut self) {
        if self.is_untouched_empty() {
            self.cached_changed = 0;
            return;
        }
        let mut kept = vec![false; self.base.len()];
        let non_tool_base = self.base.iter().filter(|b| !vnab_core::text::is_tool_comment(b)).count();
        let mut kept_non_tool = 0usize;
        let mut changed = 0usize;
        for (i, line) in self.lines.iter().enumerate() {
            let line_is_tool = vnab_core::text::is_tool_comment(line);
            match self.origin.get(i).copied().flatten() {
                Some(o) if o < self.base.len() => {
                    if self.base.get(o).is_some_and(|b| vnab_core::text::is_tool_comment(b)) {
                        continue;
                    }
                    if let Some(flag) = kept.get_mut(o)
                        && !*flag
                    {
                        *flag = true;
                        kept_non_tool += 1;
                    }
                    if !line_is_tool && self.base.get(o) != Some(line) {
                        changed += 1;
                    }
                }
                _ => {
                    if !line_is_tool {
                        changed += 1;
                    }
                }
            }
        }
        self.cached_changed = changed + non_tool_base.saturating_sub(kept_non_tool);
    }

    #[must_use]
    pub fn clamp_pos(&self, pos: DocPos) -> DocPos {
        let line = pos.line.min(self.lines.len().saturating_sub(1));
        let col = floor_char(self.line(line), pos.col);
        DocPos { line, col }
    }

    #[must_use]
    pub fn selection(&self) -> (DocPos, DocPos) {
        if self.anchor <= self.head { (self.anchor, self.head) } else { (self.head, self.anchor) }
    }

    #[must_use]
    pub fn has_selection(&self) -> bool {
        self.anchor != self.head
    }

    /// 返回供状态栏显示的 1 基光标 `(行号, 视觉列)`。
    #[must_use]
    pub fn cursor_line_col(&self) -> (usize, usize) {
        let l = self.head.line;
        let c = self.line(l).get(..floor_char(self.line(l), self.head.col)).map_or(0, |s| s.chars().count());
        (l + 1, c + 1)
    }

    /// 将 0 基原始行号映射到编辑器中的当前行号（计入上方增删行偏移）。
    #[must_use]
    pub fn line_for_origin(&self, orig_line: usize) -> usize {
        if self.origin.get(orig_line) == Some(&Some(orig_line)) {
            return orig_line;
        }
        self.origin.iter().position(|&o| o == Some(orig_line)).unwrap_or_else(|| orig_line.min(self.len().saturating_sub(1)))
    }

    /// 统计当前选区内的 Unicode 标量值个数。
    #[must_use]
    pub fn selected_char_count(&self) -> usize {
        if !self.has_selection() {
            return 0;
        }
        let (a, b) = self.selection();
        if a.line == b.line {
            let s = self.line(a.line);
            let lo = floor_char(s, a.col);
            let hi = floor_char(s, b.col);
            return s.get(lo..hi).map_or(0, |sub| sub.chars().count());
        }
        let mut total = 0usize;
        let first = self.line(a.line);
        total += first.get(floor_char(first, a.col)..).map_or(0, |sub| sub.chars().count()) + 1;
        for l in (a.line + 1)..b.line {
            total += self.line(l).chars().count() + 1;
        }
        let last = self.line(b.line);
        total += last.get(..floor_char(last, b.col)).map_or(0, |sub| sub.chars().count());
        total
    }

    /// 以 `\r\n` 拼接当前选区文本，供剪贴板复制/剪切。
    #[must_use]
    pub fn selected_text(&self) -> String {
        if !self.has_selection() {
            return String::new();
        }
        let (a, b) = self.selection();
        self.text_in_range_sep(a, b, "\r\n")
    }

    fn text_in_range_sep(&self, start: DocPos, end: DocPos, sep: &str) -> String {
        let a = self.clamp_pos(start);
        let b = self.clamp_pos(end);
        let (a, b) = if a <= b { (a, b) } else { (b, a) };
        if a.line == b.line {
            return self.line(a.line).get(a.col..b.col).unwrap_or_default().to_owned();
        }
        let mut out = String::new();
        out.push_str(self.line(a.line).get(a.col..).unwrap_or_default());
        for l in (a.line + 1)..b.line {
            out.push_str(sep);
            out.push_str(self.line(l));
        }
        out.push_str(sep);
        out.push_str(self.line(b.line).get(..b.col).unwrap_or_default());
        out
    }

    /// 底层拼接替换：用已规范化的 `\n` 文本与精确 `origins` 替换 `start..end`。
    fn apply_raw_replace(&mut self, start: DocPos, end: DocPos, norm_text: &str, origins: Vec<Option<usize>>) -> DocPos {
        let a = self.clamp_pos(start);
        let b = self.clamp_pos(end);
        let (a, b) = if a <= b { (a, b) } else { (b, a) };
        let prefix = self.line(a.line).get(..a.col).unwrap_or_default().to_owned();
        let suffix = self.line(b.line).get(b.col..).unwrap_or_default().to_owned();
        let parts: Vec<&str> = norm_text.split('\n').collect();
        let (new_lines, new_end) = if parts.len() <= 1 {
            let mid = parts.first().copied().unwrap_or_default();
            let mut single = String::with_capacity(prefix.len() + mid.len() + suffix.len());
            single.push_str(&prefix);
            single.push_str(mid);
            single.push_str(&suffix);
            (vec![single], DocPos { line: a.line, col: prefix.len() + mid.len() })
        } else {
            let mut v = Vec::with_capacity(parts.len());
            let first = parts.first().copied().unwrap_or_default();
            let last = parts.last().copied().unwrap_or_default();
            v.push(format!("{prefix}{first}"));
            for &mid in parts.get(1..parts.len().saturating_sub(1)).unwrap_or_default() {
                v.push(mid.to_owned());
            }
            v.push(format!("{last}{suffix}"));
            let end_pos = DocPos { line: a.line + parts.len() - 1, col: last.len() };
            (v, end_pos)
        };
        let mut final_origins = origins;
        final_origins.resize(new_lines.len(), None);
        self.lines.splice(a.line..=b.line, new_lines);
        self.origin.splice(a.line..=b.line, final_origins);
        self.rev = self.rev.wrapping_add(1);
        self.recompute_changed();
        new_end
    }

    /// 将 `start..end` 替换为 `text`（自动规范化换行符），同时维护 `origin` 与 Undo/Redo 栈。
    pub fn replace_range(&mut self, start: DocPos, end: DocPos, text: &str, kind: EditKind) -> bool {
        self.replace_range_at(start, end, text, kind, Instant::now())
    }

    /// 与 [`Self::replace_range`] 相同但显式传入时间戳，用于可重复的合并单元测试。
    pub fn replace_range_at(&mut self, start: DocPos, end: DocPos, text: &str, kind: EditKind, now: Instant) -> bool {
        let a = self.clamp_pos(start);
        let b = self.clamp_pos(end);
        let (a, b) = if a <= b { (a, b) } else { (b, a) };
        let norm = normalize_newlines(text);
        if (a == b && norm.is_empty()) || self.range_touches_protected(a, b) {
            return false;
        }
        let before_anchor = self.anchor;
        let before_head = self.head;
        let old_text = self.text_in_range_sep(a, b, "\n");
        let old_origins: Vec<Option<usize>> = self.origin.get(a.line..=b.line).unwrap_or_default().to_vec();
        let start_origin = self.origin.get(a.line).copied().flatten();
        let end_origin = self.origin.get(b.line).copied().flatten();

        let parts: Vec<&str> = norm.split('\n').collect();
        let new_origins = if parts.len() <= 1 {
            let mid = parts.first().copied().unwrap_or_default();
            let o = if a.line == b.line {
                start_origin
            } else if a.col == 0 && mid.is_empty() {
                end_origin.or(start_origin)
            } else {
                start_origin
            };
            vec![o]
        } else {
            let mut v = vec![None; parts.len()];
            let first = parts.first().copied().unwrap_or_default();
            if a.col == 0 && first.is_empty() && (a.line == b.line || b.col == 0) {
                if let Some(last) = v.last_mut() {
                    *last = end_origin;
                }
            } else if let Some(slot) = v.first_mut() {
                *slot = start_origin;
            }
            v
        };

        let new_end = self.apply_raw_replace(a, b, &norm, new_origins.clone());
        self.anchor = new_end;
        self.head = new_end;
        self.preferred_col_x = None;
        self.redo.clear();

        let single_line_op = a.line == b.line && a.line == new_end.line && !old_text.contains('\n') && !norm.contains('\n');
        let coalesced = if single_line_op
            && let Some(last) = self.undo.last_mut()
            && last.start.line == last.new_end.line
            && last.start.line == a.line
            && !last.old_text.contains('\n')
            && !last.new_text.contains('\n')
            && now.saturating_duration_since(last.time) <= Duration::from_millis(COALESCE_MS)
        {
            match (last.kind, kind) {
                (EditKind::InsertChar, EditKind::InsertChar) if old_text.is_empty() && last.new_end == a => {
                    last.new_text.push_str(&norm);
                    last.new_end = new_end;
                    last.after_anchor = new_end;
                    last.after_head = new_end;
                    last.time = now;
                    true
                }
                (EditKind::Backspace, EditKind::Backspace) if norm.is_empty() && new_end == a && b == last.start => {
                    last.old_text.insert_str(0, &old_text);
                    last.start = a;
                    last.new_end = new_end;
                    last.after_anchor = new_end;
                    last.after_head = new_end;
                    last.time = now;
                    true
                }
                (EditKind::Delete, EditKind::Delete) if norm.is_empty() && a == last.start => {
                    last.old_text.push_str(&old_text);
                    last.old_end.col += old_text.len();
                    last.after_anchor = new_end;
                    last.after_head = new_end;
                    last.time = now;
                    true
                }
                _ => false,
            }
        } else {
            false
        };

        if !coalesced {
            self.push_undo(EditOp {
                start: a,
                old_end: b,
                old_text,
                old_origins,
                new_end,
                new_text: norm,
                new_origins,
                before_anchor,
                before_head,
                after_anchor: new_end,
                after_head: new_end,
                kind,
                time: now,
            });
        }
        true
    }

    fn push_undo(&mut self, op: EditOp) {
        if self.undo.len() >= UNDO_CAP {
            self.undo.remove(0);
        }
        self.undo.push(op);
    }

    /// 用 `text` 替换当前选区（无选区时在光标处插入）。
    pub fn replace_selection(&mut self, text: &str, kind: EditKind) -> bool {
        let (a, b) = self.selection();
        self.replace_range(a, b, text, kind)
    }

    /// 原地修改 `line` 中的字节区间但不写入 Undo 栈（仅用于瞬态 IME 预编辑串）。
    fn set_line_span_transient(&mut self, line: usize, span: Range<usize>, text: &str) -> Range<usize> {
        let Some(slot) = self.lines.get_mut(line) else { return 0..0 };
        let s = floor_char(slot, span.start);
        let e = floor_char(slot, span.end).max(s);
        slot.replace_range(s..e, text);
        self.rev = self.rev.wrapping_add(1);
        s..(s + text.len())
    }

    // ------------------------------------------------------------------ 编辑命令

    pub fn backspace(&mut self) -> bool {
        if self.has_selection() {
            return self.replace_selection("", EditKind::Other);
        }
        let h = self.head;
        if h.col > 0 {
            let prev = prev_grapheme(self.line(h.line), h.col);
            self.replace_range(DocPos { line: h.line, col: prev }, h, "", EditKind::Backspace)
        } else if h.line > 0 {
            let prev_len = self.line(h.line - 1).len();
            self.replace_range(DocPos { line: h.line - 1, col: prev_len }, h, "", EditKind::Other)
        } else {
            false
        }
    }

    pub fn delete(&mut self) -> bool {
        if self.has_selection() {
            return self.replace_selection("", EditKind::Other);
        }
        let h = self.head;
        let len = self.line(h.line).len();
        if h.col < len {
            let next = next_grapheme(self.line(h.line), h.col);
            self.replace_range(h, DocPos { line: h.line, col: next }, "", EditKind::Delete)
        } else if h.line + 1 < self.lines.len() {
            self.replace_range(h, DocPos { line: h.line + 1, col: 0 }, "", EditKind::Other)
        } else {
            false
        }
    }

    pub fn backspace_word(&mut self) -> bool {
        if self.has_selection() {
            return self.replace_selection("", EditKind::Other);
        }
        let h = self.head;
        if h.col > 0 {
            let prev = prev_word_boundary(self.line(h.line), h.col);
            self.replace_range(DocPos { line: h.line, col: prev }, h, "", EditKind::Other)
        } else if h.line > 0 {
            let prev_len = self.line(h.line - 1).len();
            self.replace_range(DocPos { line: h.line - 1, col: prev_len }, h, "", EditKind::Other)
        } else {
            false
        }
    }

    pub fn delete_word(&mut self) -> bool {
        if self.has_selection() {
            return self.replace_selection("", EditKind::Other);
        }
        let h = self.head;
        let len = self.line(h.line).len();
        if h.col < len {
            let next = next_word_boundary(self.line(h.line), h.col);
            self.replace_range(h, DocPos { line: h.line, col: next }, "", EditKind::Other)
        } else if h.line + 1 < self.lines.len() {
            self.replace_range(h, DocPos { line: h.line + 1, col: 0 }, "", EditKind::Other)
        } else {
            false
        }
    }

    /// 插入换行并继承当前行光标之前的前导空白缩进。
    pub fn insert_newline(&mut self) -> bool {
        let (a, b) = self.selection();
        let before = self.line(a.line).get(..a.col).unwrap_or_default();
        let ws_len = before.len() - before.trim_start_matches([' ', '\t']).len();
        let indent = before.get(..ws_len).unwrap_or_default().to_owned();
        let mut insert = String::with_capacity(1 + indent.len());
        insert.push('\n');
        insert.push_str(&indent);
        self.replace_range(a, b, &insert, EditKind::Other)
    }

    /// 返回块级缩进/反缩进覆盖的闭区间行范围 `(lo, hi)`。
    fn selected_line_span(&self) -> (usize, usize) {
        let (a, b) = self.selection();
        let hi = if b.line > a.line && b.col == 0 { b.line - 1 } else { b.line };
        (a.line, hi)
    }

    /// `Tab`：存在多行选区时整块缩进，否则插入制表符 `\t`。
    pub fn indent_or_tab(&mut self) -> bool {
        let (a, b) = self.selection();
        if a.line == b.line {
            return self.replace_range(a, b, "\t", EditKind::Other);
        }
        let (lo, hi) = self.selected_line_span();
        let start = DocPos { line: lo, col: 0 };
        let old_end = DocPos { line: hi, col: self.line(hi).len() };
        let old_text = self.text_in_range_sep(start, old_end, "\n");
        let old_origins: Vec<Option<usize>> = self.origin.get(lo..=hi).unwrap_or_default().to_vec();
        let mut new_parts = Vec::with_capacity(hi - lo + 1);
        let mut delta = vec![0usize; hi - lo + 1];
        let mut any = false;
        for (idx, line_i) in (lo..=hi).enumerate() {
            let l = self.line(line_i);
            if !l.is_empty() && !self.is_line_protected(line_i) {
                any = true;
                new_parts.push(format!("\t{l}"));
                if let Some(d) = delta.get_mut(idx) {
                    *d = 1;
                }
            } else {
                new_parts.push(l.to_owned());
            }
        }
        if !any {
            return false;
        }
        let new_text = new_parts.join("\n");
        let before_anchor = self.anchor;
        let before_head = self.head;
        let new_end = self.apply_raw_replace(start, old_end, &new_text, old_origins.clone());
        let shift = |p: DocPos| -> DocPos {
            if p.line >= lo && p.line <= hi && p.col > 0 {
                DocPos { line: p.line, col: p.col + delta.get(p.line - lo).copied().unwrap_or(0) }
            } else if p.line >= lo && p.line <= hi && p == before_head.max(before_anchor) && p.col == 0 && p.line > lo {
                p
            } else if p.line >= lo && p.line <= hi {
                DocPos { line: p.line, col: p.col + delta.get(p.line - lo).copied().unwrap_or(0) }
            } else {
                p
            }
        };
        let after_anchor = self.clamp_pos(shift(before_anchor));
        let after_head = self.clamp_pos(shift(before_head));
        self.anchor = after_anchor;
        self.head = after_head;
        self.preferred_col_x = None;
        self.redo.clear();
        self.push_undo(EditOp {
            start,
            old_end,
            old_text,
            old_origins: old_origins.clone(),
            new_end,
            new_text,
            new_origins: old_origins,
            before_anchor,
            before_head,
            after_anchor,
            after_head,
            kind: EditKind::Other,
            time: Instant::now(),
        });
        true
    }

    /// `Shift+Tab`：移除当前行或所有选中行首的一个 Tab 或最多 4 个空格。
    pub fn outdent_lines(&mut self) -> bool {
        let (lo, hi) = self.selected_line_span();
        let mut removed = vec![0usize; hi - lo + 1];
        let mut any = false;
        let mut new_parts = Vec::with_capacity(hi - lo + 1);
        for (idx, line_i) in (lo..=hi).enumerate() {
            let l = self.line(line_i);
            if self.is_line_protected(line_i) {
                new_parts.push(l.to_owned());
                continue;
            }
            let cut = if l.starts_with('\t') { 1 } else { l.bytes().take(4).take_while(|&b| b == b' ').count() };
            if cut > 0 {
                any = true;
                if let Some(slot) = removed.get_mut(idx) {
                    *slot = cut;
                }
            }
            new_parts.push(l.get(cut..).unwrap_or_default().to_owned());
        }
        if !any {
            return false;
        }
        let start = DocPos { line: lo, col: 0 };
        let old_end = DocPos { line: hi, col: self.line(hi).len() };
        let old_text = self.text_in_range_sep(start, old_end, "\n");
        let old_origins: Vec<Option<usize>> = self.origin.get(lo..=hi).unwrap_or_default().to_vec();
        let new_text = new_parts.join("\n");
        let before_anchor = self.anchor;
        let before_head = self.head;
        let new_end = self.apply_raw_replace(start, old_end, &new_text, old_origins.clone());
        let unshift = |p: DocPos| -> DocPos {
            if p.line >= lo && p.line <= hi {
                let cut = removed.get(p.line - lo).copied().unwrap_or(0);
                DocPos { line: p.line, col: p.col.saturating_sub(cut) }
            } else {
                p
            }
        };
        let after_anchor = self.clamp_pos(unshift(before_anchor));
        let after_head = self.clamp_pos(unshift(before_head));
        self.anchor = after_anchor;
        self.head = after_head;
        self.preferred_col_x = None;
        self.redo.clear();
        self.push_undo(EditOp {
            start,
            old_end,
            old_text,
            old_origins: old_origins.clone(),
            new_end,
            new_text,
            new_origins: old_origins,
            before_anchor,
            before_head,
            after_anchor,
            after_head,
            kind: EditKind::Other,
            time: Instant::now(),
        });
        true
    }

    pub fn undo(&mut self) -> bool {
        let Some(op) = self.undo.pop() else { return false };
        let _ = self.apply_raw_replace(op.start, op.new_end, &op.old_text, op.old_origins.clone());
        self.anchor = self.clamp_pos(op.before_anchor);
        self.head = self.clamp_pos(op.before_head);
        self.preferred_col_x = None;
        if self.redo.len() >= UNDO_CAP {
            self.redo.remove(0);
        }
        self.redo.push(op);
        true
    }

    pub fn redo(&mut self) -> bool {
        let Some(op) = self.redo.pop() else { return false };
        let _ = self.apply_raw_replace(op.start, op.old_end, &op.new_text, op.new_origins.clone());
        self.anchor = self.clamp_pos(op.after_anchor);
        self.head = self.clamp_pos(op.after_head);
        self.preferred_col_x = None;
        if self.undo.len() >= UNDO_CAP {
            self.undo.remove(0);
        }
        self.undo.push(op);
        true
    }

    /// 放弃全部未保存修改并恢复到基线 `base`。
    pub fn reset_to_base(&mut self) {
        if self.base_was_empty {
            self.lines = vec![String::new()];
            self.origin = vec![None];
        } else {
            self.lines = self.base.clone();
            self.origin = (0..self.lines.len()).map(Some).collect();
        }
        self.anchor = DocPos::default();
        self.head = DocPos::default();
        self.preferred_col_x = None;
        self.undo.clear();
        self.redo.clear();
        self.rev = self.rev.wrapping_add(1);
        self.cached_changed = 0;
    }

    /// 保存成功后刷新基线（保留完整 Undo/Redo 历史）。
    pub fn mark_saved(&mut self) {
        let (exported, _) = self.export_lines_and_origin();
        self.base_was_empty = exported.is_empty();
        self.base = exported;
        if self.base_was_empty {
            self.origin = vec![None];
        } else {
            self.origin = (0..self.lines.len()).map(Some).collect();
        }
        self.cached_changed = 0;
    }

    // ------------------------------------------------------------------ 光标导航

    pub fn set_cursor(&mut self, pos: DocPos, extend: bool) {
        let p = self.clamp_pos(pos);
        self.head = p;
        if !extend {
            self.anchor = p;
        }
        self.preferred_col_x = None;
    }

    pub fn select_all(&mut self) {
        self.anchor = DocPos::default();
        let last = self.lines.len().saturating_sub(1);
        self.head = DocPos { line: last, col: self.line(last).len() };
        self.preferred_col_x = None;
    }

    pub fn select_line(&mut self, line: usize) {
        let line = line.min(self.lines.len().saturating_sub(1));
        self.anchor = DocPos { line, col: 0 };
        self.head = if line + 1 < self.lines.len() { DocPos { line: line + 1, col: 0 } } else { DocPos { line, col: self.line(line).len() } };
        self.preferred_col_x = None;
    }

    pub fn move_left(&mut self, extend: bool) {
        if !extend && self.has_selection() {
            let (a, _) = self.selection();
            self.anchor = a;
            self.head = a;
            self.preferred_col_x = None;
            return;
        }
        let h = self.head;
        let next = if h.col > 0 {
            DocPos { line: h.line, col: prev_grapheme(self.line(h.line), h.col) }
        } else if h.line > 0 {
            DocPos { line: h.line - 1, col: self.line(h.line - 1).len() }
        } else {
            h
        };
        self.set_cursor(next, extend);
    }

    pub fn move_right(&mut self, extend: bool) {
        if !extend && self.has_selection() {
            let (_, b) = self.selection();
            self.anchor = b;
            self.head = b;
            self.preferred_col_x = None;
            return;
        }
        let h = self.head;
        let len = self.line(h.line).len();
        let next = if h.col < len {
            DocPos { line: h.line, col: next_grapheme(self.line(h.line), h.col) }
        } else if h.line + 1 < self.lines.len() {
            DocPos { line: h.line + 1, col: 0 }
        } else {
            h
        };
        self.set_cursor(next, extend);
    }

    pub fn move_word_left(&mut self, extend: bool) {
        let h = self.head;
        let next = if h.col > 0 {
            DocPos { line: h.line, col: prev_word_boundary(self.line(h.line), h.col) }
        } else if h.line > 0 {
            DocPos { line: h.line - 1, col: self.line(h.line - 1).len() }
        } else {
            h
        };
        self.set_cursor(next, extend);
    }

    pub fn move_word_right(&mut self, extend: bool) {
        let h = self.head;
        let len = self.line(h.line).len();
        let next = if h.col < len {
            DocPos { line: h.line, col: next_word_boundary(self.line(h.line), h.col) }
        } else if h.line + 1 < self.lines.len() {
            DocPos { line: h.line + 1, col: 0 }
        } else {
            h
        };
        self.set_cursor(next, extend);
    }

    /// 垂直移动 `delta` 行并保持粘性视觉水平位置（`preferred_col_x`）。
    pub fn move_vertical_with(
        &mut self, delta: isize, extend: bool, mut col_to_x: impl FnMut(usize, &str, usize) -> f32, mut x_to_col: impl FnMut(usize, &str, f32) -> usize,
    ) {
        let base_pos = if !extend && self.has_selection() {
            let (a, b) = self.selection();
            if delta < 0 { a } else { b }
        } else {
            self.head
        };
        let target_x = self.preferred_col_x.unwrap_or_else(|| col_to_x(base_pos.line, self.line(base_pos.line), base_pos.col));
        let last = self.lines.len().saturating_sub(1);
        let (next_pos, keep_pref) = if delta < 0 && base_pos.line == 0 {
            (DocPos { line: 0, col: 0 }, false)
        } else if delta > 0 && base_pos.line == last {
            (DocPos { line: last, col: self.line(last).len() }, false)
        } else {
            let nl = usize::try_from((isize::try_from(base_pos.line).unwrap_or(0) + delta).clamp(0, isize::try_from(last).unwrap_or(0))).unwrap_or(0);
            let txt = self.line(nl);
            (DocPos { line: nl, col: floor_char(txt, x_to_col(nl, txt, target_x)) }, true)
        };
        self.head = next_pos;
        if !extend {
            self.anchor = next_pos;
        }
        self.preferred_col_x = keep_pref.then_some(target_x);
    }

    #[cfg(test)]
    pub fn move_up(&mut self, extend: bool) {
        self.move_vertical_with(-1, extend, |_, s, c| visual_col(s, c) as f32, |_, s, x| col_for_visual(s, x.round().max(0.0) as usize));
    }

    #[cfg(test)]
    pub fn move_down(&mut self, extend: bool) {
        self.move_vertical_with(1, extend, |_, s, c| visual_col(s, c) as f32, |_, s, x| col_for_visual(s, x.round().max(0.0) as usize));
    }

    #[cfg(test)]
    pub fn page_up(&mut self, rows: usize, extend: bool) {
        let d = isize::try_from(rows.max(1)).unwrap_or(20);
        self.move_vertical_with(-d, extend, |_, s, c| visual_col(s, c) as f32, |_, s, x| col_for_visual(s, x.round().max(0.0) as usize));
    }

    #[cfg(test)]
    pub fn page_down(&mut self, rows: usize, extend: bool) {
        let d = isize::try_from(rows.max(1)).unwrap_or(20);
        self.move_vertical_with(d, extend, |_, s, c| visual_col(s, c) as f32, |_, s, x| col_for_visual(s, x.round().max(0.0) as usize));
    }

    /// 智能 Home：在行首首个非空白字符与第 0 列之间切换。
    pub fn home(&mut self, extend: bool) {
        let line = self.head.line;
        let text = self.line(line);
        let first_non_ws = text.len() - text.trim_start_matches([' ', '\t']).len();
        let target_col = if self.head.col == first_non_ws || first_non_ws == text.len() { 0 } else { first_non_ws };
        self.set_cursor(DocPos { line, col: target_col }, extend);
    }

    pub fn end(&mut self, extend: bool) {
        let line = self.head.line;
        self.set_cursor(DocPos { line, col: self.line(line).len() }, extend);
    }

    pub fn doc_start(&mut self, extend: bool) {
        self.set_cursor(DocPos::default(), extend);
    }

    pub fn doc_end(&mut self, extend: bool) {
        let last = self.lines.len().saturating_sub(1);
        self.set_cursor(DocPos { line: last, col: self.line(last).len() }, extend);
    }
}

// ---------------------------------------------------------------------- GPUI CodeEditor 实体

type ActiveLineLayout = Rc<RefCell<Option<(usize, usize, Bounds<Pixels>, ExpandedShaped)>>>;
type VisibleLayouts = Rc<RefCell<HashMap<usize, (Bounds<Pixels>, ExpandedShaped)>>>;

/// 软换行模式下的单个视觉行（逻辑行的纯视觉切片）。
#[derive(Debug, Clone, Copy)]
struct WrapRow {
    line: usize,
    start: u32,
    end: u32,
    is_first: bool,
    is_last: bool,
}

/// 按住左键拖拽时的选区粒度。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DragMode {
    Char,
    Word { anchor_start: DocPos, anchor_end: DocPos },
    Line { anchor_line: usize },
}

fn line_end_after(doc: &EditorDoc, line: usize) -> DocPos {
    let line = line.min(doc.len().saturating_sub(1));
    if line + 1 < doc.len() { DocPos { line: line + 1, col: 0 } } else { DocPos { line, col: doc.line(line).len() } }
}

/// 按 `mode` 将鼠标拖拽命中位置更新到 `doc`；`anchor` 或 `head` 变化时返回 `true`。
fn apply_drag_selection(doc: &mut EditorDoc, mode: DragMode, hit: DocPos) -> bool {
    let hit = doc.clamp_pos(hit);
    let (old_anchor, old_head) = (doc.anchor, doc.head);
    match mode {
        DragMode::Char => {
            doc.head = hit;
        }
        DragMode::Word { anchor_start, anchor_end } => {
            let r = word_range_at(doc.line(hit.line), hit.col);
            let w_start = DocPos { line: hit.line, col: r.start };
            let w_end = DocPos { line: hit.line, col: r.end };
            if hit < anchor_start {
                doc.anchor = anchor_end;
                doc.head = w_start;
            } else if hit > anchor_end {
                doc.anchor = anchor_start;
                doc.head = w_end;
            } else {
                doc.anchor = anchor_start;
                doc.head = anchor_end;
            }
        }
        DragMode::Line { anchor_line } => {
            let a_line = anchor_line.min(doc.len().saturating_sub(1));
            if hit.line >= a_line {
                doc.anchor = DocPos { line: a_line, col: 0 };
                doc.head = line_end_after(doc, hit.line);
            } else {
                doc.anchor = line_end_after(doc, a_line);
                doc.head = DocPos { line: hit.line, col: 0 };
            }
        }
    }
    doc.anchor != old_anchor || doc.head != old_head
}

/// 虚拟化多行 VS Code 风格代码编辑器实体。
pub struct CodeEditor {
    doc: EditorDoc,
    focus_handle: FocusHandle,
    scroll: UniformListScrollHandle,
    /// 当前 IME 预编辑区间：`(行号, 行内字节范围)`。
    marked_range: Option<(usize, Range<usize>)>,
    /// 被当前 IME 预编辑临时覆盖的原文本（确认上屏记录 Undo 前还原）。
    marked_orig: Option<String>,
    is_selecting: bool,
    drag_mode: DragMode,
    drag_pos: Option<Point<Pixels>>,
    viewport_bounds: Rc<Cell<Bounds<Pixels>>>,
    /// 当前光标行的绘制区域与字形排版（用于像素级定位 IME 候选窗）。
    active_line_layout: ActiveLineLayout,
    /// 当前可见行的绘制区域与字形排版（用于精确鼠标命中测试）。
    visible_layouts: VisibleLayouts,
    /// 从 `Preview` 同步而来的搜索命中行列表。
    hits: Vec<usize>,
    current_hit: Option<usize>,
    hits_rev: u64,
    /// 缓存最宽行索引对应的 `(doc.rev(), folded_rev)`（供 `UniformList::with_width_from_item` 测宽）。
    widest_rev: (u64, u64),
    widest_line: Option<usize>,
    widest_last: Option<Instant>,
    /// 滚动条标记（`Rc<Vec<Mark>>`）的缓存键。
    marks_key: (u64, u64, Option<usize>, bool, bool, usize, u64),
    marks_cache: Rc<Vec<Mark>>,
    /// 缓存的结构缩进辅助线与括号配对信息（随 `doc.rev()` 变化惰性刷新）。
    structure: Option<Arc<Structure>>,
    structure_rev: u64,
    structure_last: Option<Instant>,
    /// 大文件快速键入时延迟刷新结构解析与最长行测量的防抖定时器。
    deferred_refresh: Option<gpui::Task<()>>,
    /// 记录文档是否曾成功解析为结构化文本，避免编辑途中括号临时未闭合导致辅助线闪烁。
    had_structure: bool,
    indent_step: usize,
    /// 语法着色语言类型。
    syntax_lang: SyntaxLang,
    /// 已折叠代码块起始行（0 基文档行号）。
    folded: HashSet<usize>,
    folded_rev: u64,
    /// 当前可见文档行列表（仅在存在折叠块时非空）。
    vis_lines: Vec<usize>,
    vis_lines_key: (u64, u64),
    /// 视觉软换行开关（绝不修改实际换行符）。
    word_wrap: bool,
    /// 首次绘制测得 `viewport_bounds` 前使用的预览区宽度估计值。
    fallback_width: f32,
    wrap_key: (u64, usize, u64),
    wrap_rows: Vec<WrapRow>,
    line_first_vis: Vec<usize>,
    /// 首次布局测得真实视口前暂存的居中滚动请求标记。
    pending_center_scroll: Rc<Cell<bool>>,
    /// 光标移动或编辑后延迟确保光标在纵横视口内可见的标记。
    need_scroll_caret: Cell<bool>,
}

impl EventEmitter<EditorEvent> for CodeEditor {}

impl Focusable for CodeEditor {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl CodeEditor {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        lines: Vec<String>, base: Vec<String>, origin: Vec<Option<usize>>, initial_structure: Option<Arc<Structure>>, syntax_lang: SyntaxLang, word_wrap: bool,
        fallback_width: f32, cx: &mut Context<Self>,
    ) -> Self {
        let doc = EditorDoc::new(lines, base, origin);
        let rev = doc.rev();
        let had_structure = initial_structure.is_some();
        let indent_step = initial_structure.as_ref().map_or(2, |s| s.indent_step(doc.lines()));
        Self {
            doc,
            focus_handle: cx.focus_handle(),
            scroll: UniformListScrollHandle::new(),
            marked_range: None,
            marked_orig: None,
            is_selecting: false,
            drag_mode: DragMode::Char,
            drag_pos: None,
            viewport_bounds: Rc::new(Cell::new(Bounds::default())),
            active_line_layout: Rc::new(RefCell::new(None)),
            visible_layouts: Rc::new(RefCell::new(HashMap::new())),
            hits: Vec::new(),
            current_hit: None,
            hits_rev: 0,
            widest_rev: (u64::MAX, 0),
            widest_line: None,
            widest_last: None,
            marks_key: (u64::MAX, 0, None, false, false, 0, 0),
            marks_cache: Rc::default(),
            structure: initial_structure,
            structure_rev: rev,
            structure_last: None,
            deferred_refresh: None,
            had_structure,
            indent_step,
            syntax_lang,
            folded: HashSet::new(),
            folded_rev: 0,
            vis_lines: Vec::new(),
            vis_lines_key: (u64::MAX, 0),
            word_wrap,
            fallback_width,
            wrap_key: (u64::MAX, 0, 0),
            wrap_rows: Vec::new(),
            line_first_vis: Vec::new(),
            pending_center_scroll: Rc::new(Cell::new(false)),
            need_scroll_caret: Cell::new(false),
        }
    }

    /// 同步当前可见文档行列表（存在折叠块时跳过被折叠的内部行）。
    fn sync_vis_lines(&mut self) {
        let key = (self.doc.rev(), self.folded_rev);
        if self.vis_lines_key == key {
            return;
        }
        self.vis_lines_key = key;
        let Some(st) = &self.structure else {
            if !self.folded.is_empty() {
                self.folded.clear();
                self.folded_rev = self.folded_rev.wrapping_add(1);
            }
            self.vis_lines.clear();
            return;
        };
        if self.folded.is_empty() {
            self.vis_lines.clear();
            return;
        }
        let before = self.folded.len();
        self.folded.retain(|l| st.opens.contains_key(l));
        if self.folded.len() != before {
            self.folded_rev = self.folded_rev.wrapping_add(1);
            self.vis_lines_key = (self.doc.rev(), self.folded_rev);
        }
        if self.folded.is_empty() {
            self.vis_lines.clear();
        } else {
            self.vis_lines = st.visible(&self.folded, self.doc.len());
        }
    }

    #[inline]
    fn vis_doc_len(&self) -> usize {
        if self.vis_lines.is_empty() { self.doc.len() } else { self.vis_lines.len() }
    }

    #[inline]
    fn vis_doc_line(&self, vis_idx: usize) -> usize {
        if self.vis_lines.is_empty() { vis_idx } else { self.vis_lines.get(vis_idx).copied().unwrap_or(0) }
    }

    #[inline]
    fn vis_idx_of_line(&self, line: usize) -> usize {
        if self.vis_lines.is_empty() {
            line.min(self.doc.len().saturating_sub(1))
        } else {
            match self.vis_lines.binary_search(&line) {
                Ok(i) => i,
                Err(i) => i.saturating_sub(1),
            }
        }
    }

    /// 确保目标文档行未被折叠隐藏（编辑 / 搜索 / 跳转 / 光标进入时自动展开外层块）。
    fn reveal_line(&mut self, line: usize) {
        if self.folded.is_empty() {
            return;
        }
        if let Some(st) = &self.structure {
            let before = self.folded.len();
            st.reveal(&mut self.folded, line);
            if self.folded.len() != before {
                self.folded_rev = self.folded_rev.wrapping_add(1);
                self.sync_vis_lines();
            }
        }
    }

    /// 折叠 / 展开以 0 基文档行 `line` 开头的代码块。
    pub fn toggle_fold(&mut self, line: usize, cx: &mut Context<Self>) {
        self.ensure_structure(cx);
        let Some(st) = &self.structure else { return };
        if !st.opens.contains_key(&line) {
            return;
        }
        if !self.folded.remove(&line) {
            self.folded.insert(line);
            if let Some(b) = st.block_at(line)
                && self.doc.head.line > b.open
                && self.doc.head.line <= b.close
            {
                let pos = DocPos { line, col: self.doc.line(line).len() };
                self.doc.anchor = pos;
                self.doc.head = pos;
            }
        }
        self.folded_rev = self.folded_rev.wrapping_add(1);
        self.sync_vis_lines();
        self.ensure_wrap();
        cx.notify();
    }

    /// 全部折叠或展开当前文档的所有可折叠代码块。
    pub fn set_fold_all(&mut self, fold: bool, cx: &mut Context<Self>) {
        self.ensure_structure(cx);
        let Some(st) = &self.structure else { return };
        if fold {
            self.folded = st.opens.keys().copied().collect();
            // 若光标落入折叠块内部，挪到其最外层可见块首，避免光标不可见。
            self.folded_rev = self.folded_rev.wrapping_add(1);
            self.sync_vis_lines();
            let vidx = self.vis_idx_of_line(self.doc.head.line);
            let visible_line = self.vis_doc_line(vidx);
            if visible_line != self.doc.head.line {
                let pos = DocPos { line: visible_line, col: 0 };
                self.doc.anchor = pos;
                self.doc.head = pos;
            }
        } else {
            self.folded.clear();
            self.folded_rev = self.folded_rev.wrapping_add(1);
            self.sync_vis_lines();
        }
        self.ensure_wrap();
        cx.notify();
    }

    /// 返回 `(可折叠块总数, 当前已折叠块数)`；无结构化块时返回 `None`。
    #[must_use]
    pub fn fold_stats(&self) -> Option<(usize, usize)> {
        let st = self.structure.as_deref()?;
        if st.opens.is_empty() {
            return None;
        }
        let active_folded = self.folded.iter().filter(|l| st.opens.contains_key(l)).count();
        Some((st.opens.len(), active_folded))
    }

    fn wrap_cols(&self) -> usize {
        let mut vp_w = f32::from(self.viewport_bounds.get().size.width);
        if vp_w <= 40.0 {
            vp_w = f32::from(self.scroll.0.borrow().base_handle.bounds().size.width);
        }
        if vp_w <= 40.0 && self.fallback_width > 40.0 {
            vp_w = self.fallback_width;
        }
        let avail = if vp_w <= 40.0 { 680.0 } else { (vp_w - self.gutter_width() - PAD - crate::scrollbar::GUTTER - 12.0).max(60.0) };
        wrap::cols_for_px(avail, CHAR_W)
    }

    fn ensure_wrap(&mut self) {
        self.sync_vis_lines();
        if !self.word_wrap {
            if !self.wrap_rows.is_empty() {
                self.wrap_rows.clear();
                self.line_first_vis.clear();
                self.wrap_key = (u64::MAX, 0, 0);
            }
            return;
        }
        let cols = self.wrap_cols();
        let key = (self.doc.rev(), cols, self.folded_rev);
        if self.wrap_key == key && !self.wrap_rows.is_empty() {
            return;
        }
        self.wrap_key = key;
        let lines = self.doc.lines();
        let vis_count = self.vis_doc_len();
        self.wrap_rows.clear();
        self.wrap_rows.reserve(vis_count);
        self.line_first_vis.clear();
        self.line_first_vis.resize(lines.len(), 0);
        let mut last_vis_row = 0usize;
        let mut prev_doc_line = 0usize;
        for vi in 0..vis_count {
            let line_idx = self.vis_doc_line(vi);
            while prev_doc_line < line_idx && prev_doc_line < self.line_first_vis.len() {
                self.line_first_vis[prev_doc_line] = last_vis_row;
                prev_doc_line += 1;
            }
            let first_row = self.wrap_rows.len();
            if let Some(slot) = self.line_first_vis.get_mut(line_idx) {
                *slot = first_row;
            }
            last_vis_row = first_row;
            prev_doc_line = line_idx + 1;
            let text = lines.get(line_idx).map_or("", String::as_str);
            if text.is_empty() || (text.len() <= cols && !text.as_bytes().contains(&b'\t')) {
                self.wrap_rows.push(WrapRow { line: line_idx, start: 0, end: u32::try_from(text.len()).unwrap_or(u32::MAX), is_first: true, is_last: true });
            } else {
                let ranges = wrap::wrap_ranges(text, cols);
                let last = ranges.len().saturating_sub(1);
                for (k, r) in ranges.into_iter().enumerate() {
                    self.wrap_rows.push(WrapRow {
                        line: line_idx,
                        start: u32::try_from(r.start).unwrap_or(u32::MAX),
                        end: u32::try_from(r.end).unwrap_or(u32::MAX),
                        is_first: k == 0,
                        is_last: k == last,
                    });
                }
            }
        }
        while prev_doc_line < self.line_first_vis.len() {
            self.line_first_vis[prev_doc_line] = last_vis_row;
            prev_doc_line += 1;
        }
    }

    fn vis_row_of(&self, pos: DocPos) -> usize {
        if !self.word_wrap || self.wrap_rows.is_empty() {
            return self.vis_idx_of_line(pos.line);
        }
        let mut r = self.line_first_vis.get(pos.line).copied().unwrap_or(0);
        while let Some(wr) = self.wrap_rows.get(r) {
            if wr.line != pos.line || wr.is_last || pos.col < wr.end as usize {
                return r;
            }
            r += 1;
        }
        self.wrap_rows.len().saturating_sub(1)
    }

    /// 超过该行数时在连续打字期间防抖重算结构分析与全量最长行，保证 60fps 键入流畅度。
    const LARGE_DOC_LINES: usize = 4096;
    const LARGE_DEBOUNCE_MS: u64 = 240;

    fn schedule_deferred_refresh(&mut self, cx: &mut Context<Self>) {
        if self.deferred_refresh.is_some() {
            return;
        }
        let delay = Duration::from_millis(Self::LARGE_DEBOUNCE_MS + 10);
        self.deferred_refresh = Some(cx.spawn(async move |weak, cx| {
            cx.background_executor().timer(delay).await;
            let _ = weak.update(cx, |ed, cx| {
                ed.deferred_refresh = None;
                ed.structure_last = None;
                ed.widest_last = None;
                cx.notify();
            });
        }));
    }

    fn ensure_structure(&mut self, cx: &mut Context<Self>) {
        let rev = self.doc.rev();
        if self.structure_rev == rev {
            return;
        }
        let n = self.doc.len();
        if n > Self::LARGE_DOC_LINES && self.structure_last.is_some_and(|t| t.elapsed() < Duration::from_millis(Self::LARGE_DEBOUNCE_MS)) {
            // 行数变动时丢弃旧结构（由 `had_structure` 平滑回退到缩进台阶辅助线，不闪烁），待键入停顿后重算。
            if self.structure.as_ref().is_some_and(|s| s.inner.len() != n) {
                self.structure = None;
            }
            self.schedule_deferred_refresh(cx);
            return;
        }
        self.structure_rev = rev;
        self.structure_last = Some(Instant::now());
        if let Some(st) = structure::analyze(self.doc.lines()).map(Arc::new) {
            self.indent_step = st.indent_step(self.doc.lines());
            self.had_structure = true;
            self.structure = Some(st);
        } else {
            self.structure = None;
        }
        self.sync_vis_lines();
    }

    #[must_use]
    pub fn doc(&self) -> &EditorDoc {
        &self.doc
    }

    #[must_use]
    pub fn is_dirty(&self) -> bool {
        self.doc.is_dirty()
    }

    #[must_use]
    pub fn changed_count(&self) -> usize {
        self.doc.changed_count()
    }

    #[must_use]
    pub fn can_undo(&self) -> bool {
        self.doc.can_undo()
    }

    #[must_use]
    pub fn can_redo(&self) -> bool {
        self.doc.can_redo()
    }

    #[must_use]
    pub fn cursor_line_col(&self) -> (usize, usize) {
        self.doc.cursor_line_col()
    }

    #[must_use]
    pub fn selected_char_count(&self) -> usize {
        self.doc.selected_char_count()
    }

    #[must_use]
    pub fn selected_text(&self) -> String {
        self.doc.selected_text()
    }

    #[must_use]
    pub fn export_lines_and_origin(&self) -> (Vec<String>, Vec<Option<usize>>) {
        self.doc.export_lines_and_origin()
    }

    /// 从 `Preview::find` 同步搜索命中高亮。
    pub fn set_hits(&mut self, hits: Vec<usize>, current_hit: Option<usize>, cx: &mut Context<Self>) {
        if self.hits != hits || self.current_hit != current_hit {
            self.hits = hits;
            self.current_hit = current_hit;
            self.hits_rev = self.hits_rev.wrapping_add(1);
            cx.notify();
        }
    }

    fn center_scroll_on_caret(&mut self) {
        self.ensure_wrap();
        let vis = self.vis_row_of(self.doc.head);
        self.scroll.scroll_to_item(vis, ScrollStrategy::Center);
        let b = self.viewport_bounds.get();
        let measured = f32::from(b.size.width) > 40.0 && f32::from(b.size.height) > 1.0;
        self.pending_center_scroll.set(!measured);
        self.need_scroll_caret.set(true);
    }

    /// 测得真实视口尺寸后（首次挂载或调整宽度）刷新软换行并补执行待定居中跳转。
    fn reconcile_after_layout(&mut self, cx: &mut Context<Self>) {
        let prev_key = self.wrap_key;
        self.ensure_wrap();
        let wrap_changed = self.wrap_key != prev_key;
        if self.pending_center_scroll.take() {
            let vis = self.vis_row_of(self.doc.head);
            self.scroll.scroll_to_item(vis, ScrollStrategy::Center);
            cx.notify();
        } else if wrap_changed {
            cx.notify();
        }
    }

    /// 将光标跳至 0 基行号 `line` 并居中滚入视口（如从表格/树状视图双击跳转）。
    pub fn jump_to_line(&mut self, line: usize, cx: &mut Context<Self>) {
        self.cancel_marked();
        let line = line.min(self.doc.len().saturating_sub(1));
        self.reveal_line(line);
        self.doc.set_cursor(DocPos { line, col: 0 }, false);
        self.center_scroll_on_caret();
        cx.notify();
    }

    /// 选中 `line` 上的搜索命中区间（UTF-8 字节范围 `start..end`）并居中滚动。
    pub fn select_match(&mut self, line: usize, start: usize, end: usize, cx: &mut Context<Self>) {
        self.cancel_marked();
        let line = line.min(self.doc.len().saturating_sub(1));
        self.reveal_line(line);
        let txt = self.doc.line(line);
        let s = floor_char(txt, start);
        let e = floor_char(txt, end).max(s);
        self.doc.anchor = DocPos { line, col: s };
        self.doc.head = DocPos { line, col: e };
        self.doc.preferred_col_x = None;
        self.center_scroll_on_caret();
        cx.notify();
    }

    pub fn mark_saved(&mut self, cx: &mut Context<Self>) {
        self.doc.mark_saved();
        self.marks_key.0 = u64::MAX;
        cx.notify();
    }

    pub fn reset_to_base(&mut self, cx: &mut Context<Self>) {
        self.cancel_marked();
        self.pending_center_scroll.set(false);
        self.doc.reset_to_base();
        self.scroll.scroll_to_item(0, ScrollStrategy::Top);
        cx.emit(EditorEvent::Changed);
        cx.notify();
    }

    pub fn undo_edit(&mut self, cx: &mut Context<Self>) {
        self.cancel_marked();
        if self.doc.undo() {
            self.ensure_caret_visible();
            cx.emit(EditorEvent::Changed);
            cx.notify();
        }
    }

    pub fn redo_edit(&mut self, cx: &mut Context<Self>) {
        self.cancel_marked();
        if self.doc.redo() {
            self.ensure_caret_visible();
            cx.emit(EditorEvent::Changed);
            cx.notify();
        }
    }

    pub fn copy_to_clipboard(&self, cx: &mut Context<Self>) {
        let text = self.doc.selected_text();
        if !text.is_empty() {
            cx.write_to_clipboard(ClipboardItem::new_string(text));
        }
    }

    pub fn is_caret_on_protected(&self) -> bool {
        self.doc.selection_touches_protected()
    }

    pub fn cut_to_clipboard(&mut self, cx: &mut Context<Self>) {
        self.cancel_marked();
        if self.doc.selection_touches_protected() {
            cx.notify();
            return;
        }
        let text = self.doc.selected_text();
        if !text.is_empty() {
            cx.write_to_clipboard(ClipboardItem::new_string(text));
            if self.doc.replace_selection("", EditKind::Other) {
                self.ensure_caret_visible();
                cx.emit(EditorEvent::Changed);
                cx.notify();
            }
        }
    }

    pub fn paste_from_clipboard(&mut self, cx: &mut Context<Self>) {
        self.cancel_marked();
        if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text())
            && self.doc.replace_selection(&text, EditKind::Other)
        {
            self.ensure_caret_visible();
            cx.emit(EditorEvent::Changed);
            cx.notify();
        }
    }

    pub fn select_all_text(&mut self, cx: &mut Context<Self>) {
        self.cancel_marked();
        self.doc.select_all();
        cx.notify();
    }

    /// 拖选超出编辑器视口边缘时执行平滑纵横自动滚动（由 `preview::tick` 驱动）。
    pub fn autoscroll(&mut self, cx: &mut Context<Self>) -> bool {
        if !self.is_selecting {
            return false;
        }
        let Some(pos) = self.drag_pos else { return false };
        let b = self.viewport_bounds.get();
        let (top, bottom) = (f32::from(b.top()), f32::from(b.bottom()));
        let text_left = f32::from(b.left()) + self.gutter_width() + PAD;
        let text_right = f32::from(b.right()) - crate::scrollbar::GUTTER;
        if bottom <= top {
            return false;
        }
        let y = f32::from(pos.y);
        let dy = if y < top {
            ((top - y) / 18.0).clamp(1.0, 5.0) * ROW
        } else if y > bottom {
            -((y - bottom) / 18.0).clamp(1.0, 5.0) * ROW
        } else {
            0.0
        };
        let x = f32::from(pos.x);
        let dx = if self.drag_mode == DragMode::Char && text_right > text_left {
            if x < text_left {
                ((text_left - x) / 12.0).clamp(1.0, 6.0) * CHAR_W
            } else if x > text_right {
                -((x - text_right) / 12.0).clamp(1.0, 6.0) * CHAR_W
            } else {
                0.0
            }
        } else {
            0.0
        };
        if dy == 0.0 && dx == 0.0 {
            return false;
        }
        let handle = self.scroll.0.borrow().base_handle.clone();
        let off = handle.offset();
        let max_y = f32::from(handle.max_offset().height);
        let max_x = f32::from(handle.max_offset().width);
        let ny = (f32::from(off.y) + dy).clamp(-max_y, 0.0);
        let nx = (f32::from(off.x) + dx).clamp(-max_x, 0.0);
        handle.set_offset(point(px(nx), px(ny)));
        let n = self.doc.len();
        let hit = if dy > 0.0 {
            let vis = ((-ny) / ROW).floor().max(0.0) as usize;
            if self.word_wrap && !self.wrap_rows.is_empty() {
                let wr = self.wrap_rows[vis.min(self.wrap_rows.len() - 1)];
                DocPos { line: wr.line, col: wr.start as usize }
            } else {
                DocPos { line: vis.min(n.saturating_sub(1)), col: 0 }
            }
        } else if dy < 0.0 {
            let vis = (((-ny) + f32::from(b.size.height)) / ROW).floor() as usize;
            if self.word_wrap && !self.wrap_rows.is_empty() {
                let wr = self.wrap_rows[vis.min(self.wrap_rows.len() - 1)];
                DocPos { line: wr.line, col: wr.end as usize }
            } else {
                let line = vis.min(n.saturating_sub(1));
                DocPos { line, col: self.doc.line(line).len() }
            }
        } else {
            let line = self.doc.head.line;
            if dx > 0.0 { DocPos { line, col: 0 } } else { DocPos { line, col: self.doc.line(line).len() } }
        };
        let _ = apply_drag_selection(&mut self.doc, self.drag_mode, hit);
        cx.notify();
        true
    }

    fn cancel_marked(&mut self) {
        if let Some((line, span)) = self.marked_range.take() {
            let orig = self.marked_orig.take().unwrap_or_default();
            let restored = self.doc.set_line_span_transient(line, span, &orig);
            self.doc.anchor = DocPos { line, col: restored.end };
            self.doc.head = DocPos { line, col: restored.end };
        } else {
            self.marked_orig = None;
        }
    }

    fn gutter_width(&self) -> f32 {
        let fold_extra = if self.structure.as_ref().is_some_and(|s| !s.opens.is_empty()) { FOLD_W } else { 0.0 };
        self.doc.len().max(1).to_string().len() as f32 * CHAR_W + 22.0 + fold_extra
    }

    fn page_rows(&self) -> usize {
        let h = f32::from(self.viewport_bounds.get().size.height);
        ((h / ROW).floor() as usize).saturating_sub(2).max(5)
    }

    fn ensure_caret_visible(&mut self) {
        self.pending_center_scroll.set(false);
        self.need_scroll_caret.set(true);
        self.reveal_line(self.doc.head.line);
        self.ensure_wrap();
        let vis_row = self.vis_row_of(self.doc.head);
        let (bounds, off) = {
            let st = self.scroll.0.borrow();
            (st.base_handle.bounds(), st.base_handle.offset())
        };
        let vh = f32::from(bounds.size.height);
        if vh <= 1.0 {
            self.scroll.scroll_to_item(vis_row, ScrollStrategy::Center);
            return;
        }
        let scrolled_y = -f32::from(off.y);
        let line_top = vis_row as f32 * ROW;
        let line_bot = line_top + ROW;
        if line_top < scrolled_y {
            self.scroll.scroll_to_item(vis_row, ScrollStrategy::Top);
        } else if line_bot > scrolled_y + vh {
            self.scroll.scroll_to_item(vis_row, ScrollStrategy::Bottom);
        }
    }

    fn widest_line(&mut self, cx: &mut Context<Self>) -> Option<usize> {
        self.sync_vis_lines();
        let key = (self.doc.rev(), self.folded_rev);
        if self.widest_rev == key {
            return self.widest_line;
        }
        let vis_n = self.vis_doc_len();
        if self.vis_lines.is_empty()
            && vis_n > Self::LARGE_DOC_LINES
            && let Some(prev) = self.widest_line.filter(|&i| i < vis_n)
            && self.widest_last.is_some_and(|t| t.elapsed() < Duration::from_millis(Self::LARGE_DEBOUNCE_MS))
        {
            let cur = self.doc.head.line.min(vis_n.saturating_sub(1));
            if cur != prev && tabs::visual_width(self.doc.line(cur)) > tabs::visual_width(self.doc.line(prev)) {
                self.widest_line = Some(cur);
            }
            self.schedule_deferred_refresh(cx);
            return self.widest_line;
        }
        let best = (0..vis_n).max_by_key(|&vi| tabs::visual_width(self.doc.line(self.vis_doc_line(vi))));
        self.widest_rev = key;
        self.widest_line = best;
        self.widest_last = Some(Instant::now());
        best
    }

    fn marks(&mut self) -> Rc<Vec<Mark>> {
        let total = if self.word_wrap && !self.wrap_rows.is_empty() { self.wrap_rows.len() } else { self.vis_doc_len() };
        let key = (self.doc.rev(), self.hits_rev, self.current_hit, theme::is_dark(), self.word_wrap, total, self.folded_rev);
        if self.marks_key == key {
            return self.marks_cache.clone();
        }
        let n = self.doc.len();
        let mut v = Vec::new();
        if n > 0 && total > 0 {
            let vis_of = |line: usize| -> usize {
                if self.word_wrap && !self.line_first_vis.is_empty() { self.line_first_vis.get(line).copied().unwrap_or(0) } else { self.vis_idx_of_line(line) }
            };
            let at = |line: usize| (vis_of(line) as f32 + 0.5) / total as f32;
            if self.doc.is_dirty() {
                for row in 0..n {
                    if self.doc.is_line_modified(row) {
                        v.push(Mark { at: at(row), color: success() });
                    }
                }
            }
            for &h in &self.hits {
                if h < n {
                    v.push(Mark { at: at(h), color: warning() });
                }
            }
            if let Some(cur) = self.current_hit
                && cur < n
            {
                v.push(Mark { at: at(cur), color: accent() });
            }
        }
        let rc = Rc::new(v);
        self.marks_key = key;
        self.marks_cache = rc.clone();
        rc
    }

    fn shape_plain(text: &str, window: &Window) -> ExpandedShaped {
        let exp = ExpandedLine::new(text);
        let run = TextRun {
            len: exp.text.len(),
            font: font(MONO_FONT),
            color: rgb(theme::text()).into(),
            background_color: None,
            underline: None,
            strikethrough: None,
        };
        let shaped = window.text_system().shape_line(exp.text.clone(), px(FONT), &[run], None);
        ExpandedShaped { shaped, exp }
    }

    fn hit_test_point(&self, pos: Point<Pixels>, window: &Window) -> (DocPos, bool) {
        let (bounds, off) = {
            let st = self.scroll.0.borrow();
            (st.base_handle.bounds(), st.base_handle.offset())
        };
        let gutter_w = self.gutter_width();
        let text_left = gutter_w + PAD;
        let in_gutter = f32::from(pos.x - bounds.left()) < gutter_w;
        let y = f32::from(pos.y - bounds.top() - off.y);
        let vis_doc_n = self.vis_doc_len();
        let last_line = if vis_doc_n == 0 { 0 } else { self.vis_doc_line(vis_doc_n - 1) };
        if y < 0.0 {
            return (DocPos { line: 0, col: 0 }, in_gutter);
        }
        let raw_vis = (y / ROW).floor() as usize;
        let wrapped = self.word_wrap && !self.wrap_rows.is_empty();
        let total = if wrapped { self.wrap_rows.len() } else { vis_doc_n };
        if raw_vis >= total {
            if in_gutter {
                return (DocPos { line: last_line, col: 0 }, true);
            }
            return (DocPos { line: last_line, col: self.doc.line(last_line).len() }, false);
        }
        let (line, slice_start, slice_end) = if wrapped {
            let wr = self.wrap_rows[raw_vis];
            (wr.line, wr.start as usize, wr.end as usize)
        } else {
            let dl = self.vis_doc_line(raw_vis);
            (dl, 0, self.doc.line(dl).len())
        };
        if in_gutter {
            return (DocPos { line, col: 0 }, true);
        }
        let full = self.doc.line(line);
        let slice = full.get(slice_start..slice_end.min(full.len())).unwrap_or_default();
        let local_col = if slice.is_empty() {
            0
        } else if let Some((lb, shaped)) = self.visible_layouts.borrow().get(&raw_vis) {
            let local_x = pos.x - lb.left();
            if local_x <= px(0.) { 0 } else { floor_char(slice, shaped.raw_for_x(local_x)) }
        } else {
            let local_x = f32::from(pos.x - bounds.left() - off.x) - text_left;
            if local_x <= 0.0 {
                0
            } else {
                let shaped = Self::shape_plain(slice, window);
                floor_char(slice, shaped.raw_for_x(px(local_x)))
            }
        };
        (DocPos { line, col: floor_char(full, slice_start + local_col) }, false)
    }

    fn move_vertical_ui(&mut self, delta: isize, extend: bool, window: &Window, cx: &mut Context<Self>) {
        self.cancel_marked();
        self.ensure_wrap();
        let layouts = self.visible_layouts.clone();
        if self.word_wrap && !self.wrap_rows.is_empty() {
            let base_pos = if !extend && self.doc.has_selection() {
                let (a, b) = self.doc.selection();
                if delta < 0 { a } else { b }
            } else {
                self.doc.head
            };
            let cur_vis = self.vis_row_of(base_pos);
            let cur_wr = self.wrap_rows[cur_vis];
            let cur_slice = self.doc.line(cur_wr.line).get(cur_wr.start as usize..cur_wr.end as usize).unwrap_or_default();
            let cur_local = base_pos.col.saturating_sub(cur_wr.start as usize).min(cur_slice.len());
            let target_x = self.doc.preferred_col_x.unwrap_or_else(|| {
                if cur_slice.is_empty() {
                    0.0
                } else if let Some((_, shaped)) = layouts.borrow().get(&cur_vis) {
                    f32::from(shaped.x_for_raw(floor_char(cur_slice, cur_local)))
                } else {
                    f32::from(Self::shape_plain(cur_slice, window).x_for_raw(floor_char(cur_slice, cur_local)))
                }
            });
            let last_vis = self.wrap_rows.len().saturating_sub(1);
            let (next_pos, keep_pref) = if delta < 0 && cur_vis == 0 {
                (DocPos { line: 0, col: 0 }, false)
            } else if delta > 0 && cur_vis == last_vis {
                let last_l = self.wrap_rows[last_vis].line;
                (DocPos { line: last_l, col: self.doc.line(last_l).len() }, false)
            } else {
                let nv = usize::try_from((isize::try_from(cur_vis).unwrap_or(0) + delta).clamp(0, isize::try_from(last_vis).unwrap_or(0))).unwrap_or(0);
                let wr = self.wrap_rows[nv];
                let full = self.doc.line(wr.line);
                let slice = full.get(wr.start as usize..wr.end as usize).unwrap_or_default();
                let local = if slice.is_empty() || target_x <= 0.0 {
                    0
                } else if let Some((_, shaped)) = layouts.borrow().get(&nv) {
                    floor_char(slice, shaped.raw_for_x(px(target_x)))
                } else {
                    floor_char(slice, Self::shape_plain(slice, window).raw_for_x(px(target_x)))
                };
                // 非末段软换行切片避免精确落于 `wr.end`，使光标停留在目标视觉行上。
                let adjusted = if !wr.is_last && local == slice.len() && !slice.is_empty() { prev_grapheme(slice, local) } else { local };
                (DocPos { line: wr.line, col: floor_char(full, wr.start as usize + adjusted) }, true)
            };
            self.doc.head = next_pos;
            if !extend {
                self.doc.anchor = next_pos;
            }
            self.doc.preferred_col_x = keep_pref.then_some(target_x);
            self.ensure_caret_visible();
            cx.notify();
            return;
        }
        if !self.vis_lines.is_empty() {
            let base_pos = if !extend && self.doc.has_selection() {
                let (a, b) = self.doc.selection();
                if delta < 0 { a } else { b }
            } else {
                self.doc.head
            };
            let cur_vis = self.vis_idx_of_line(base_pos.line);
            let cur_text = self.doc.line(base_pos.line);
            let target_x = self.doc.preferred_col_x.unwrap_or_else(|| {
                if cur_text.is_empty() {
                    0.0
                } else if let Some((_, shaped)) = layouts.borrow().get(&cur_vis) {
                    f32::from(shaped.x_for_raw(floor_char(cur_text, base_pos.col)))
                } else {
                    f32::from(Self::shape_plain(cur_text, window).x_for_raw(floor_char(cur_text, base_pos.col)))
                }
            });
            let last_vis = self.vis_lines.len().saturating_sub(1);
            let (next_pos, keep_pref) = if delta < 0 && cur_vis == 0 {
                (DocPos { line: self.vis_lines[0], col: 0 }, false)
            } else if delta > 0 && cur_vis == last_vis {
                let last_l = self.vis_lines[last_vis];
                (DocPos { line: last_l, col: self.doc.line(last_l).len() }, false)
            } else {
                let nv = usize::try_from((isize::try_from(cur_vis).unwrap_or(0) + delta).clamp(0, isize::try_from(last_vis).unwrap_or(0))).unwrap_or(0);
                let target_line = self.vis_lines[nv];
                let txt = self.doc.line(target_line);
                let col = if txt.is_empty() || target_x <= 0.0 {
                    0
                } else if let Some((_, shaped)) = layouts.borrow().get(&nv) {
                    floor_char(txt, shaped.raw_for_x(px(target_x)))
                } else {
                    floor_char(txt, Self::shape_plain(txt, window).raw_for_x(px(target_x)))
                };
                (DocPos { line: target_line, col }, true)
            };
            self.doc.head = next_pos;
            if !extend {
                self.doc.anchor = next_pos;
            }
            self.doc.preferred_col_x = keep_pref.then_some(target_x);
            self.ensure_caret_visible();
            cx.notify();
            return;
        }
        self.doc.move_vertical_with(
            delta,
            extend,
            |line, text, col| {
                if text.is_empty() {
                    0.0
                } else if let Some((_, shaped)) = layouts.borrow().get(&line) {
                    f32::from(shaped.x_for_raw(floor_char(text, col)))
                } else {
                    f32::from(Self::shape_plain(text, window).x_for_raw(floor_char(text, col)))
                }
            },
            |line, txt, target_x| {
                if txt.is_empty() || target_x <= 0.0 {
                    0
                } else if let Some((_, shaped)) = layouts.borrow().get(&line) {
                    floor_char(txt, shaped.raw_for_x(px(target_x)))
                } else {
                    floor_char(txt, Self::shape_plain(txt, window).raw_for_x(px(target_x)))
                }
            },
        );
        self.ensure_caret_visible();
        cx.notify();
    }

    // ------------------------------------------------------------------ 键盘动作

    fn on_left(&mut self, _: &Left, _: &mut Window, cx: &mut Context<Self>) {
        self.cancel_marked();
        self.doc.move_left(false);
        self.ensure_caret_visible();
        cx.notify();
    }

    fn on_right(&mut self, _: &Right, _: &mut Window, cx: &mut Context<Self>) {
        self.cancel_marked();
        self.doc.move_right(false);
        self.ensure_caret_visible();
        cx.notify();
    }

    fn on_up(&mut self, _: &Up, window: &mut Window, cx: &mut Context<Self>) {
        self.move_vertical_ui(-1, false, window, cx);
    }

    fn on_down(&mut self, _: &Down, window: &mut Window, cx: &mut Context<Self>) {
        self.move_vertical_ui(1, false, window, cx);
    }

    fn on_select_left(&mut self, _: &SelectLeft, _: &mut Window, cx: &mut Context<Self>) {
        self.cancel_marked();
        self.doc.move_left(true);
        self.ensure_caret_visible();
        cx.notify();
    }

    fn on_select_right(&mut self, _: &SelectRight, _: &mut Window, cx: &mut Context<Self>) {
        self.cancel_marked();
        self.doc.move_right(true);
        self.ensure_caret_visible();
        cx.notify();
    }

    fn on_select_up(&mut self, _: &SelectUp, window: &mut Window, cx: &mut Context<Self>) {
        self.move_vertical_ui(-1, true, window, cx);
    }

    fn on_select_down(&mut self, _: &SelectDown, window: &mut Window, cx: &mut Context<Self>) {
        self.move_vertical_ui(1, true, window, cx);
    }

    fn on_word_left(&mut self, _: &WordLeft, _: &mut Window, cx: &mut Context<Self>) {
        self.cancel_marked();
        self.doc.move_word_left(false);
        self.ensure_caret_visible();
        cx.notify();
    }

    fn on_word_right(&mut self, _: &WordRight, _: &mut Window, cx: &mut Context<Self>) {
        self.cancel_marked();
        self.doc.move_word_right(false);
        self.ensure_caret_visible();
        cx.notify();
    }

    fn on_select_word_left(&mut self, _: &SelectWordLeft, _: &mut Window, cx: &mut Context<Self>) {
        self.cancel_marked();
        self.doc.move_word_left(true);
        self.ensure_caret_visible();
        cx.notify();
    }

    fn on_select_word_right(&mut self, _: &SelectWordRight, _: &mut Window, cx: &mut Context<Self>) {
        self.cancel_marked();
        self.doc.move_word_right(true);
        self.ensure_caret_visible();
        cx.notify();
    }

    fn on_home(&mut self, _: &Home, _: &mut Window, cx: &mut Context<Self>) {
        self.cancel_marked();
        self.doc.home(false);
        self.ensure_caret_visible();
        cx.notify();
    }

    fn on_end(&mut self, _: &End, _: &mut Window, cx: &mut Context<Self>) {
        self.cancel_marked();
        self.doc.end(false);
        self.ensure_caret_visible();
        cx.notify();
    }

    fn on_select_home(&mut self, _: &SelectHome, _: &mut Window, cx: &mut Context<Self>) {
        self.cancel_marked();
        self.doc.home(true);
        self.ensure_caret_visible();
        cx.notify();
    }

    fn on_select_end(&mut self, _: &SelectEnd, _: &mut Window, cx: &mut Context<Self>) {
        self.cancel_marked();
        self.doc.end(true);
        self.ensure_caret_visible();
        cx.notify();
    }

    fn on_doc_start(&mut self, _: &DocStart, _: &mut Window, cx: &mut Context<Self>) {
        self.cancel_marked();
        self.doc.doc_start(false);
        self.ensure_caret_visible();
        cx.notify();
    }

    fn on_doc_end(&mut self, _: &DocEnd, _: &mut Window, cx: &mut Context<Self>) {
        self.cancel_marked();
        self.doc.doc_end(false);
        self.ensure_caret_visible();
        cx.notify();
    }

    fn on_select_doc_start(&mut self, _: &SelectDocStart, _: &mut Window, cx: &mut Context<Self>) {
        self.cancel_marked();
        self.doc.doc_start(true);
        self.ensure_caret_visible();
        cx.notify();
    }

    fn on_select_doc_end(&mut self, _: &SelectDocEnd, _: &mut Window, cx: &mut Context<Self>) {
        self.cancel_marked();
        self.doc.doc_end(true);
        self.ensure_caret_visible();
        cx.notify();
    }

    fn on_page_up(&mut self, _: &PageUp, window: &mut Window, cx: &mut Context<Self>) {
        let rows = isize::try_from(self.page_rows()).unwrap_or(20);
        self.move_vertical_ui(-rows, false, window, cx);
    }

    fn on_page_down(&mut self, _: &PageDown, window: &mut Window, cx: &mut Context<Self>) {
        let rows = isize::try_from(self.page_rows()).unwrap_or(20);
        self.move_vertical_ui(rows, false, window, cx);
    }

    fn on_select_page_up(&mut self, _: &SelectPageUp, window: &mut Window, cx: &mut Context<Self>) {
        let rows = isize::try_from(self.page_rows()).unwrap_or(20);
        self.move_vertical_ui(-rows, true, window, cx);
    }

    fn on_select_page_down(&mut self, _: &SelectPageDown, window: &mut Window, cx: &mut Context<Self>) {
        let rows = isize::try_from(self.page_rows()).unwrap_or(20);
        self.move_vertical_ui(rows, true, window, cx);
    }

    fn on_backspace(&mut self, _: &Backspace, _: &mut Window, cx: &mut Context<Self>) {
        self.cancel_marked();
        if self.doc.backspace() {
            self.ensure_caret_visible();
            cx.emit(EditorEvent::Changed);
            cx.notify();
        }
    }

    fn on_delete(&mut self, _: &Delete, _: &mut Window, cx: &mut Context<Self>) {
        self.cancel_marked();
        if self.doc.delete() {
            self.ensure_caret_visible();
            cx.emit(EditorEvent::Changed);
            cx.notify();
        }
    }

    fn on_backspace_word(&mut self, _: &BackspaceWord, _: &mut Window, cx: &mut Context<Self>) {
        self.cancel_marked();
        if self.doc.backspace_word() {
            self.ensure_caret_visible();
            cx.emit(EditorEvent::Changed);
            cx.notify();
        }
    }

    fn on_delete_word(&mut self, _: &DeleteWord, _: &mut Window, cx: &mut Context<Self>) {
        self.cancel_marked();
        if self.doc.delete_word() {
            self.ensure_caret_visible();
            cx.emit(EditorEvent::Changed);
            cx.notify();
        }
    }

    fn on_enter(&mut self, _: &Enter, _: &mut Window, cx: &mut Context<Self>) {
        self.cancel_marked();
        if self.doc.insert_newline() {
            self.ensure_caret_visible();
            cx.emit(EditorEvent::Changed);
            cx.notify();
        }
    }

    fn on_shift_enter(&mut self, _: &ShiftEnter, _: &mut Window, cx: &mut Context<Self>) {
        self.cancel_marked();
        if self.doc.insert_newline() {
            self.ensure_caret_visible();
            cx.emit(EditorEvent::Changed);
            cx.notify();
        }
    }

    fn on_tab(&mut self, _: &Tab, _: &mut Window, cx: &mut Context<Self>) {
        self.cancel_marked();
        if self.doc.indent_or_tab() {
            self.ensure_caret_visible();
            cx.emit(EditorEvent::Changed);
            cx.notify();
        }
    }

    fn on_outdent(&mut self, _: &Outdent, _: &mut Window, cx: &mut Context<Self>) {
        self.cancel_marked();
        if self.doc.outdent_lines() {
            self.ensure_caret_visible();
            cx.emit(EditorEvent::Changed);
            cx.notify();
        }
    }

    fn on_select_all(&mut self, _: &SelectAll, _: &mut Window, cx: &mut Context<Self>) {
        self.select_all_text(cx);
    }

    fn on_copy(&mut self, _: &Copy, _: &mut Window, cx: &mut Context<Self>) {
        self.copy_to_clipboard(cx);
    }

    fn on_cut(&mut self, _: &Cut, _: &mut Window, cx: &mut Context<Self>) {
        self.cut_to_clipboard(cx);
    }

    fn on_paste(&mut self, _: &Paste, _: &mut Window, cx: &mut Context<Self>) {
        self.paste_from_clipboard(cx);
    }

    fn on_undo(&mut self, _: &Undo, _: &mut Window, cx: &mut Context<Self>) {
        self.undo_edit(cx);
    }

    fn on_redo(&mut self, _: &Redo, _: &mut Window, cx: &mut Context<Self>) {
        self.redo_edit(cx);
    }

    fn on_escape(&mut self, _: &Escape, _: &mut Window, cx: &mut Context<Self>) {
        if self.marked_range.is_some() {
            self.cancel_marked();
            cx.notify();
            return;
        }
        if self.doc.has_selection() {
            self.doc.anchor = self.doc.head;
            cx.notify();
            return;
        }
        cx.propagate();
    }

    // ------------------------------------------------------------------ 鼠标交互

    fn on_left_down(&mut self, ev: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        cx.stop_propagation();
        window.focus(&self.focus_handle);
        cx.emit(EditorEvent::Interacted);
        self.cancel_marked();
        self.pending_center_scroll.set(false);
        self.doc.preferred_col_x = None;
        let (pos, in_gutter) = self.hit_test_point(ev.position, window);
        if in_gutter || ev.click_count >= 3 {
            self.doc.select_line(pos.line);
            self.is_selecting = true;
            self.drag_mode = DragMode::Line { anchor_line: pos.line };
            self.drag_pos = Some(ev.position);
            cx.notify();
            return;
        }
        if ev.click_count == 2 {
            let r = word_range_at(self.doc.line(pos.line), pos.col);
            let a = DocPos { line: pos.line, col: r.start };
            let b = DocPos { line: pos.line, col: r.end };
            self.doc.anchor = a;
            self.doc.head = b;
            self.is_selecting = true;
            self.drag_mode = DragMode::Word { anchor_start: a, anchor_end: b };
            self.drag_pos = Some(ev.position);
            cx.notify();
            return;
        }
        self.doc.set_cursor(pos, ev.modifiers.shift);
        self.is_selecting = true;
        self.drag_mode = DragMode::Char;
        self.drag_pos = Some(ev.position);
        cx.notify();
    }

    fn on_right_down(&mut self, ev: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        cx.stop_propagation();
        window.focus(&self.focus_handle);
        cx.emit(EditorEvent::Interacted);
        self.cancel_marked();
        let (pos, _) = self.hit_test_point(ev.position, window);
        let inside_sel = self.doc.has_selection() && {
            let (a, b) = self.doc.selection();
            pos >= a && pos <= b
        };
        if !inside_sel {
            self.doc.set_cursor(pos, false);
        }
        cx.emit(EditorEvent::ContextMenu(ev.position));
        cx.notify();
    }

    fn drag_move(&mut self, pos: Point<Pixels>, window: &Window, cx: &mut Context<Self>) {
        if !self.is_selecting {
            return;
        }
        self.drag_pos = Some(pos);
        let (hit, _) = self.hit_test_point(pos, window);
        if apply_drag_selection(&mut self.doc, self.drag_mode, hit) {
            cx.notify();
        }
    }

    fn drag_end(&mut self) {
        self.is_selecting = false;
        self.drag_mode = DragMode::Char;
        self.drag_pos = None;
    }
}

// ---------------------------------------------------------------------- EntityInputHandler（O(line_len) IME 输入法接入）

impl EntityInputHandler for CodeEditor {
    fn text_for_range(
        &mut self, range_utf16: Range<usize>, actual_range: &mut Option<Range<usize>>, _window: &mut Window, _cx: &mut Context<Self>,
    ) -> Option<String> {
        let line = self.doc.line(self.doc.head.line);
        let range = range_from_utf16(line, &range_utf16);
        actual_range.replace(range_to_utf16(line, &range));
        Some(line.get(range).unwrap_or_default().to_owned())
    }

    fn selected_text_range(&mut self, _ignore_disabled_input: bool, _window: &mut Window, _cx: &mut Context<Self>) -> Option<UTF16Selection> {
        let line_idx = self.doc.head.line;
        let line = self.doc.line(line_idx);
        if self.doc.anchor.line == line_idx {
            let s = self.doc.anchor.col.min(self.doc.head.col);
            let e = self.doc.anchor.col.max(self.doc.head.col);
            let reversed = self.doc.head.col < self.doc.anchor.col;
            Some(UTF16Selection { range: range_to_utf16(line, &(s..e)), reversed })
        } else {
            let c = self.doc.head.col;
            Some(UTF16Selection { range: range_to_utf16(line, &(c..c)), reversed: false })
        }
    }

    fn marked_text_range(&self, _window: &mut Window, _cx: &mut Context<Self>) -> Option<Range<usize>> {
        let (line_idx, range) = self.marked_range.as_ref()?;
        if *line_idx != self.doc.head.line {
            return None;
        }
        Some(range_to_utf16(self.doc.line(*line_idx), range))
    }

    fn unmark_text(&mut self, _window: &mut Window, _cx: &mut Context<Self>) {
        if let Some((line, span)) = self.marked_range.take() {
            let composed = self.doc.line(line).get(span.clone()).unwrap_or_default().to_owned();
            let orig = self.marked_orig.take().unwrap_or_default();
            if composed != orig {
                let restored = self.doc.set_line_span_transient(line, span, &orig);
                let _ = self.doc.replace_range(DocPos { line, col: restored.start }, DocPos { line, col: restored.end }, &composed, EditKind::Other);
            }
        } else {
            self.marked_orig = None;
        }
    }

    fn replace_text_in_range(&mut self, range_utf16: Option<Range<usize>>, new_text: &str, _window: &mut Window, cx: &mut Context<Self>) {
        let (start, end) = if let Some(r16) = range_utf16 {
            self.cancel_marked();
            let line = self.doc.head.line;
            let r = range_from_utf16(self.doc.line(line), &r16);
            (DocPos { line, col: r.start }, DocPos { line, col: r.end })
        } else if let Some((line, span)) = self.marked_range.take() {
            let orig = self.marked_orig.take().unwrap_or_default();
            let restored = self.doc.set_line_span_transient(line, span, &orig);
            (DocPos { line, col: restored.start }, DocPos { line, col: restored.end })
        } else {
            self.doc.selection()
        };
        let is_single_char = start == end && !new_text.contains('\n') && !new_text.contains('\r') && new_text.chars().count() == 1;
        let kind = if is_single_char { EditKind::InsertChar } else { EditKind::Other };
        if self.doc.replace_range(start, end, new_text, kind) {
            self.ensure_caret_visible();
            cx.emit(EditorEvent::Changed);
        }
        cx.notify();
    }

    fn replace_and_mark_text_in_range(
        &mut self, range_utf16: Option<Range<usize>>, new_text: &str, new_selected_range_utf16: Option<Range<usize>>, _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.doc.selection_touches_protected() {
            self.cancel_marked();
            cx.notify();
            return;
        }
        if self.marked_range.is_none() && range_utf16.is_none() && self.doc.has_selection() {
            let _ = self.doc.replace_selection("", EditKind::Other);
            cx.emit(EditorEvent::Changed);
        }
        let line = self.doc.head.line;
        let replace_span = if let Some(r16) = range_utf16 {
            if self.marked_range.is_some() {
                self.cancel_marked();
            }
            range_from_utf16(self.doc.line(line), &r16)
        } else if let Some((ml, ref r)) = self.marked_range
            && ml == line
        {
            r.clone()
        } else {
            self.cancel_marked();
            let c = self.doc.head.col;
            c..c
        };
        if self.marked_orig.is_none() {
            self.marked_orig = Some(self.doc.line(line).get(replace_span.clone()).unwrap_or_default().to_owned());
        }
        let clean = normalize_newlines(new_text).replace('\n', " ");
        let new_span = self.doc.set_line_span_transient(line, replace_span, &clean);
        if clean.is_empty() {
            self.marked_range = None;
            self.marked_orig = None;
        } else {
            self.marked_range = Some((line, new_span.clone()));
        }
        let sel_range = crate::input::compute_marked_selection(self.doc.line(line), new_span.start, &clean, new_selected_range_utf16.as_ref());
        self.doc.anchor = DocPos { line, col: sel_range.start };
        self.doc.head = DocPos { line, col: sel_range.end };
        self.doc.preferred_col_x = None;
        self.ensure_caret_visible();
        cx.notify();
    }

    fn bounds_for_range(&mut self, range_utf16: Range<usize>, bounds: Bounds<Pixels>, _window: &mut Window, _cx: &mut Context<Self>) -> Option<Bounds<Pixels>> {
        if let Some((line_idx, slice_start, lb, shaped)) = self.active_line_layout.borrow().as_ref()
            && *line_idx == self.doc.head.line
        {
            let line = self.doc.line(*line_idx);
            let r = range_from_utf16(line, &range_utf16);
            let s = r.start.saturating_sub(*slice_start);
            let e = r.end.saturating_sub(*slice_start);
            return Some(Bounds::from_corners(point(lb.left() + shaped.x_for_raw(s), lb.top()), point(lb.left() + shaped.x_for_raw(e), lb.bottom())));
        }
        Some(Bounds::new(bounds.origin, size(px(2.), px(ROW))))
    }

    fn character_index_for_point(&mut self, pos: Point<Pixels>, _window: &mut Window, _cx: &mut Context<Self>) -> Option<usize> {
        let guard = self.active_line_layout.borrow();
        let (line_idx, slice_start, lb, shaped) = guard.as_ref()?;
        if *line_idx != self.doc.head.line {
            return None;
        }
        let local = lb.localize(&pos)?;
        let utf8 = shaped.raw_index_for_x(local.x)?;
        Some(utf8_to_utf16(self.doc.line(*line_idx), slice_start + utf8))
    }
}

// ---------------------------------------------------------------------- 自定义 GPUI 绘制元素

/// 置于编辑器容器内的零尺寸宿主元素：注册 IME 所需的 `ElementInputHandler` 及拖选时的全窗口鼠标监听。
struct EditorInputHost {
    editor: Entity<CodeEditor>,
    viewport_bounds: Rc<Cell<Bounds<Pixels>>>,
    pending_center_scroll: Rc<Cell<bool>>,
}

impl IntoElement for EditorInputHost {
    type Element = Self;

    fn into_element(self) -> Self::Element {
        self
    }
}

impl Element for EditorInputHost {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(&mut self, _: Option<&GlobalElementId>, _: Option<&gpui::InspectorElementId>, window: &mut Window, cx: &mut App) -> (LayoutId, ()) {
        let style = Style { position: gpui::Position::Absolute, inset: gpui::Edges::all(px(0.).into()), ..Default::default() };
        (window.request_layout(style, [], cx), ())
    }

    fn prepaint(
        &mut self, _: Option<&GlobalElementId>, _: Option<&gpui::InspectorElementId>, bounds: Bounds<Pixels>, _: &mut (), window: &mut Window, _: &mut App,
    ) {
        let prev = self.viewport_bounds.get();
        let prev_w = f32::from(prev.size.width);
        let prev_h = f32::from(prev.size.height);
        self.viewport_bounds.set(bounds);
        // 注册免劫持热区，防止触控/左键平移模式劫持代码编辑器的多行拖选。
        crate::touch::no_pan(window, bounds);
        let new_w = f32::from(bounds.size.width);
        let new_h = f32::from(bounds.size.height);
        let resized = (new_w - prev_w).abs() > 1.0;
        let became_ready = (prev_w <= 40.0 || prev_h <= 1.0) && new_w > 40.0 && new_h > 1.0;
        if resized || (became_ready && self.pending_center_scroll.get()) {
            let weak = self.editor.downgrade();
            window.on_next_frame(move |_, cx| {
                let _ = weak.update(cx, |ed, cx| ed.reconcile_after_layout(cx));
            });
        }
    }

    fn paint(
        &mut self, _: Option<&GlobalElementId>, _: Option<&gpui::InspectorElementId>, bounds: Bounds<Pixels>, _: &mut (), _: &mut (), window: &mut Window,
        cx: &mut App,
    ) {
        let focus = self.editor.read(cx).focus_handle.clone();
        window.handle_input(&focus, ElementInputHandler::new(bounds, self.editor.clone()), cx);
        let weak = self.editor.downgrade();
        let weak_up = weak.clone();
        window.on_mouse_event(move |ev: &MouseMoveEvent, phase, window, cx| {
            if phase != DispatchPhase::Capture {
                return;
            }
            let _ = weak.update(cx, |ed, cx| {
                if ed.is_selecting {
                    if ev.pressed_button == Some(MouseButton::Left) {
                        ed.drag_move(ev.position, window, cx);
                    } else {
                        ed.drag_end();
                    }
                }
            });
        });
        window.on_mouse_event(move |ev: &MouseUpEvent, phase, _window, cx| {
            if phase == DispatchPhase::Capture && ev.button == MouseButton::Left {
                let _ = weak_up.update(cx, |ed, _| ed.drag_end());
            }
        });
    }
}

/// 合并语法着色、控制符着色与可选 IME 下划线，生成互不重叠的 `TextRun` 切片序列。
fn build_line_runs(
    text: &str, base: TextRun, ctrl_color: gpui::Hsla, ctrls: &[Range<usize>], syntax: &[(Range<usize>, SyntaxKind)], marked: Option<&Range<usize>>,
) -> Vec<TextRun> {
    let n = text.len();
    if n == 0 {
        return Vec::new();
    }
    let mark = marked.map(|m| {
        let ms = floor_char(text, m.start);
        let me = floor_char(text, m.end).max(ms);
        ms..me
    });
    if ctrls.is_empty() && syntax.is_empty() && mark.is_none() {
        return vec![base];
    }
    let mut cuts = vec![0usize, n];
    for r in ctrls {
        let s = floor_char(text, r.start);
        let e = floor_char(text, r.end);
        if s < e {
            cuts.push(s);
            cuts.push(e);
        }
    }
    for (r, _) in syntax {
        let s = floor_char(text, r.start);
        let e = floor_char(text, r.end);
        if s < e {
            cuts.push(s);
            cuts.push(e);
        }
    }
    if let Some(ref m) = mark
        && m.start < m.end
    {
        cuts.push(m.start);
        cuts.push(m.end);
    }
    cuts.sort_unstable();
    cuts.dedup();
    let mut runs = Vec::with_capacity(cuts.len());
    for pair in cuts.windows(2) {
        let (s, e) = (pair[0], pair[1]);
        if e <= s {
            continue;
        }
        let is_ctrl = ctrls.iter().any(|r| r.start <= s && e <= r.end);
        let syn = syntax.iter().find(|(r, _)| r.start <= s && e <= r.end).map(|(_, k)| *k);
        let is_marked = mark.as_ref().is_some_and(|m| m.start <= s && e <= m.end);
        let fg = if is_ctrl {
            ctrl_color
        } else if let Some(k) = syn {
            gpui::Hsla::from(rgb(k.color(false)))
        } else {
            base.color
        };
        runs.push(TextRun {
            len: e - s,
            color: fg,
            underline: is_marked.then_some(UnderlineStyle { color: Some(fg), thickness: px(1.0), wavy: false }),
            ..base.clone()
        });
    }
    runs
}

/// 自定义单行画布元素：绘制控制符底色、配对括号高亮、选区底块、等宽 `ShapedLine`
/// （含控制符着色与 IME 下划线）、结构缩进辅助线以及按 `x_for_index` 精确定位的 2px 强调色光标。
struct EditorLineElement {
    vis_idx: usize,
    line_idx: usize,
    slice_start: usize,
    text: SharedString,
    line_kind: markup::LineKind,
    sel_span: Option<(usize, usize, bool)>,
    guides: Vec<(usize, bool)>,
    bracket_pairs: Vec<Range<usize>>,
    ctrl_spans: Vec<Range<usize>>,
    syntax_spans: Vec<(Range<usize>, SyntaxKind)>,
    marked: Option<Range<usize>>,
    caret_col: Option<usize>,
    focused: bool,
    word_wrap: bool,
    gutter_pad: f32,
    scroll: UniformListScrollHandle,
    viewport_bounds: Rc<Cell<Bounds<Pixels>>>,
    need_scroll_caret: Rc<Cell<bool>>,
    active_line_layout: ActiveLineLayout,
    visible_layouts: VisibleLayouts,
}

impl IntoElement for EditorLineElement {
    type Element = Self;

    fn into_element(self) -> Self::Element {
        self
    }
}

impl Element for EditorLineElement {
    type RequestLayoutState = Option<ExpandedShaped>;
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self, _: Option<&GlobalElementId>, _: Option<&gpui::InspectorElementId>, window: &mut Window, cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let color = gpui::Hsla::from(rgb(match self.line_kind {
            markup::LineKind::Normal => theme::text(),
            markup::LineKind::ToolComment => theme::tool_comment(),
            markup::LineKind::Comment => theme::comment(),
            markup::LineKind::Directive => theme::directive(),
        }));
        let ctrl_color = gpui::Hsla::from(rgb(theme::ctrl_fg()));
        let shaped = if self.text.is_empty() {
            None
        } else {
            let exp = ExpandedLine::from_shared(&self.text);
            let exp_ctrls: Vec<Range<usize>> = self.ctrl_spans.iter().map(|r| exp.map_range(r.clone())).collect();
            let exp_syn: Vec<(Range<usize>, SyntaxKind)> = self.syntax_spans.iter().map(|(r, k)| (exp.map_range(r.clone()), *k)).collect();
            let exp_marked = self.marked.as_ref().map(|r| exp.map_range(r.clone()));
            let base_run = TextRun { len: exp.text.len(), font: font(MONO_FONT), color, background_color: None, underline: None, strikethrough: None };
            let runs = build_line_runs(&exp.text, base_run, ctrl_color, &exp_ctrls, &exp_syn, exp_marked.as_ref());
            let line = window.text_system().shape_line(exp.text.clone(), px(FONT), &runs, None);
            Some(ExpandedShaped { shaped: line, exp })
        };
        let content_w = shaped.as_ref().map_or(0.0, |l| f32::from(l.width())) + if self.word_wrap { 12.0 } else { 48.0 };
        let mut style = Style::default();
        style.size.width = px(content_w).into();
        style.size.height = px(ROW).into();
        (window.request_layout(style, [], cx), shaped)
    }

    fn prepaint(
        &mut self, _: Option<&GlobalElementId>, _: Option<&gpui::InspectorElementId>, _: Bounds<Pixels>, _: &mut Self::RequestLayoutState, _: &mut Window,
        _: &mut App,
    ) {
    }

    fn paint(
        &mut self, _: Option<&GlobalElementId>, _: Option<&gpui::InspectorElementId>, bounds: Bounds<Pixels>, shaped: &mut Self::RequestLayoutState,
        _: &mut (), window: &mut Window, cx: &mut App,
    ) {
        let x_for = |idx: usize| -> Pixels {
            match shaped.as_ref() {
                Some(l) => l.x_for_raw(floor_char(&self.text, idx)),
                None => px(0.),
            }
        };
        let line_w = shaped.as_ref().map_or(px(0.), ExpandedShaped::width);

        // 非软换行模式下，光标超出水平可视区时自动横向跟随滚动。
        if !self.word_wrap
            && let Some(col) = self.caret_col
            && self.need_scroll_caret.get()
        {
            self.need_scroll_caret.set(false);
            let caret_x = f32::from(x_for(col));
            let vp_w = f32::from(self.viewport_bounds.get().size.width);
            let text_vp = (vp_w - self.gutter_pad - crate::scrollbar::GUTTER).max(40.0);
            let base = self.scroll.0.borrow().base_handle.clone();
            let off = base.offset();
            let cur_sx = (-f32::from(off.x)).max(0.0);
            let max_sx = f32::from(base.max_offset().width).max(0.0);
            let mut new_sx = cur_sx;
            if caret_x < cur_sx + 8.0 {
                new_sx = (caret_x - 16.0).max(0.0);
            } else if caret_x > cur_sx + text_vp - 20.0 {
                new_sx = (caret_x - text_vp + 32.0).clamp(0.0, max_sx.max(caret_x));
            }
            if (new_sx - cur_sx).abs() > 0.5 {
                base.set_offset(point(px(-new_sx), off.y));
            }
        }

        // 行内文本控制符背后的淡色胶囊底块。
        for r in &self.ctrl_spans {
            if r.start < r.end && r.end <= self.text.len() {
                let x0 = x_for(r.start);
                let x1 = x_for(r.end);
                if x1 > x0 {
                    window.paint_quad(fill(
                        Bounds::from_corners(point(bounds.left() + x0, bounds.top() + px(1.5)), point(bounds.left() + x1, bounds.bottom() - px(1.5))),
                        rgba(theme::ctrl_bg()),
                    ));
                }
            }
        }

        // 匹配括号高亮块（配色与阅读模式保持一致）。
        for r in &self.bracket_pairs {
            if r.start < r.end && r.end <= self.text.len() {
                let x0 = x_for(r.start);
                let x1 = x_for(r.end);
                if x1 > x0 {
                    window.paint_quad(fill(
                        Bounds::from_corners(point(bounds.left() + x0, bounds.top()), point(bounds.left() + x1, bounds.bottom())),
                        rgba(theme::bracket_pair()),
                    ));
                }
            }
        }

        // 选区高亮块。
        if let Some((start, end, continues_next)) = self.sel_span {
            let x0 = x_for(start);
            let x1 = if continues_next { line_w + px(CHAR_W) } else { x_for(end) };
            if x1 > x0 {
                let sel_color = if self.focused { theme::text_sel() } else { (theme::text_sel() & 0xffff_ff00) | 0x2a };
                window.paint_quad(fill(
                    Bounds::from_corners(point(bounds.left() + x0, bounds.top()), point(bounds.left() + x1, bounds.bottom())),
                    rgba(sel_color),
                ));
            }
        }

        // 结构缩进辅助线（在展开后的 4 列制表位空格上按精确列坐标绘制，与阅读模式完全一致）。
        if !self.guides.is_empty()
            && let Some(es) = shaped.as_ref()
        {
            let lead = es.exp.leading_spaces();
            let mut mapped: Vec<(usize, bool)> = Vec::with_capacity(self.guides.len());
            for &(cols, active) in &self.guides {
                if cols < lead {
                    if let Some(last) = mapped.last_mut()
                        && last.0 == cols
                    {
                        last.1 |= active;
                    } else {
                        mapped.push((cols, active));
                    }
                }
            }
            for (cols, active) in mapped {
                let x = es.x_for_leading_col(cols);
                window.paint_quad(fill(
                    Bounds::new(point(bounds.left() + x, bounds.top()), size(px(1.), bounds.size.height)),
                    rgba(if active { theme::guide_active() } else { theme::guide() }),
                ));
            }
        }

        let caret_x_pos = self.caret_col.map(x_for);

        // 在 20px 行高内垂直居中绘制文本。
        if let Some(line) = shaped.take() {
            let lh = px(FONT * 1.35);
            let y_off = ((bounds.size.height - lh) / 2.0).max(px(0.));
            let _ = line.paint(point(bounds.left(), bounds.top() + y_off), lh, window, cx);
            if self.caret_col.is_some() {
                *self.active_line_layout.borrow_mut() = Some((self.line_idx, self.slice_start, bounds, line.clone()));
            }
            self.visible_layouts.borrow_mut().insert(self.vis_idx, (bounds, line));
        } else if self.caret_col.is_some() {
            let empty_line = window.text_system().shape_line(SharedString::default(), px(FONT), &[], None);
            let empty_exp = ExpandedShaped { shaped: empty_line, exp: ExpandedLine::new("") };
            *self.active_line_layout.borrow_mut() = Some((self.line_idx, self.slice_start, bounds, empty_exp));
        }

        // 聚焦时绘制清晰的 2px 强调色光标。
        if self.focused
            && let Some(cx_pos) = caret_x_pos
        {
            window.paint_quad(fill(
                Bounds::new(point(bounds.left() + cx_pos, bounds.top() + px(1.5)), size(px(2.), bounds.size.height - px(3.))),
                rgb(theme::accent()),
            ));
        }
    }
}

// ---------------------------------------------------------------------- 渲染

fn slice_spans(spans: &[Range<usize>], start: usize, end: usize) -> Vec<Range<usize>> {
    spans
        .iter()
        .filter_map(|r| {
            let s = r.start.max(start);
            let e = r.end.min(end);
            (s < e).then_some((s - start)..(e - start))
        })
        .collect()
}

fn slice_syntax(spans: &[(Range<usize>, SyntaxKind)], start: usize, end: usize) -> Vec<(Range<usize>, SyntaxKind)> {
    spans
        .iter()
        .filter_map(|(r, k)| {
            let s = r.start.max(start);
            let e = r.end.min(end);
            (s < e).then_some(((s - start)..(e - start), *k))
        })
        .collect()
}

impl Render for CodeEditor {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.ensure_structure(cx);
        self.ensure_wrap();
        let wrapped = self.word_wrap && !self.wrap_rows.is_empty();
        let row_count = if wrapped { self.wrap_rows.len() } else { self.vis_doc_len() };
        let syntax_lang = self.syntax_lang;
        let has_fold = self.structure.as_ref().is_some_and(|s| !s.opens.is_empty());
        let widest = if wrapped { None } else { self.widest_line(cx) };
        let marks = self.marks();
        let focused = self.focus_handle.is_focused(window);
        let word_wrap = self.word_wrap;
        let gutter = self.gutter_width();
        let gutter_pad = gutter + PAD;
        let scroll_handle = self.scroll.clone();
        let vp_bounds = self.viewport_bounds.clone();
        let need_scroll = Rc::new(Cell::new(self.need_scroll_caret.take()));
        let active_layout = self.active_line_layout.clone();
        let vis_layouts = self.visible_layouts.clone();
        let entity = cx.entity();
        let structure = self.structure.clone();
        let had_structure = self.had_structure;
        let indent_step = self.indent_step;

        vis_layouts.borrow_mut().clear();

        let base_list = crate::scrollbar::list_marked_rc(
            "code-editor-rows",
            row_count,
            &self.scroll,
            marks,
            cx.processor(move |this, range: Range<usize>, _w, cx| {
                let mut out: Vec<AnyElement> = Vec::with_capacity(range.len());
                let scroll_x = if word_wrap { 0.0 } else { (-f32::from(this.scroll.0.borrow().base_handle.offset().x)).max(0.0) };
                let has_sel = this.doc.has_selection();
                let (sel_a, sel_b) = this.doc.selection();
                let caret_line = this.doc.head.line;
                let caret_col = this.doc.head.col;
                let current_block = structure.as_ref().and_then(|st| st.current(caret_line));
                let pair_block = current_block.and_then(|k| structure.as_ref()?.blocks.get(k)).filter(|b| b.pair);
                let use_wrap = this.word_wrap && !this.wrap_rows.is_empty();
                for vis_idx in range {
                    let (line_idx, start, end, is_first, is_last) = if use_wrap {
                        let Some(&wr) = this.wrap_rows.get(vis_idx) else { continue };
                        (wr.line, wr.start as usize, wr.end as usize, wr.is_first, wr.is_last)
                    } else {
                        let dl = this.vis_doc_line(vis_idx);
                        let len = this.doc.line(dl).len();
                        (dl, 0, len, true, true)
                    };
                    let full_txt = this.doc.line(line_idx);
                    let safe_start = floor_char(full_txt, start);
                    let safe_end = floor_char(full_txt, end).max(safe_start);
                    let slice_txt = full_txt.get(safe_start..safe_end).unwrap_or_default();
                    let is_caret_line = line_idx == caret_line;
                    let local_caret = if is_caret_line && ((caret_col >= safe_start && caret_col < safe_end) || (is_last && caret_col >= safe_start)) {
                        Some(caret_col.saturating_sub(safe_start).min(slice_txt.len()))
                    } else {
                        None
                    };
                    let modified = this.doc.is_line_modified(line_idx);
                    let hit_now = this.current_hit == Some(line_idx);
                    let found = !hit_now && this.hits.binary_search(&line_idx).is_ok();
                    let sel_span = if has_sel && line_idx >= sel_a.line && line_idx <= sel_b.line {
                        let ls = if line_idx == sel_a.line { sel_a.col } else { 0 };
                        let le = if line_idx == sel_b.line { sel_b.col } else { full_txt.len() };
                        let vs = ls.max(safe_start);
                        let ve = le.min(safe_end);
                        let continues = (!is_last && le > safe_end) || (is_last && line_idx < sel_b.line);
                        if ve > vs || continues { Some((vs.saturating_sub(safe_start), ve.saturating_sub(safe_start), continues)) } else { None }
                    } else {
                        None
                    };
                    let guides: Vec<(usize, bool)> = if !is_first {
                        Vec::new()
                    } else if let Some(st) = &structure {
                        st.guides(line_idx).into_iter().map(|(at, k)| (at, Some(k) == current_block)).collect()
                    } else if had_structure {
                        structure::fallback_guides(full_txt, indent_step)
                    } else {
                        Vec::new()
                    };
                    let mut full_pairs = Vec::new();
                    if let Some(b) = pair_block {
                        if b.open == line_idx {
                            full_pairs.push(b.open_at..b.open_at + 1);
                        }
                        if b.close == line_idx {
                            full_pairs.push(b.close_at..b.close_at + 1);
                        }
                    }
                    let bracket_pairs = slice_spans(&full_pairs, safe_start, safe_end);
                    let line_kind = markup::line_kind(full_txt);
                    let (ctrl_spans, syntax_spans) = if line_kind != markup::LineKind::Normal {
                        (Vec::new(), Vec::new())
                    } else if syntax_lang.is_code() {
                        (Vec::new(), slice_syntax(&syntax::highlight_line(syntax_lang, full_txt), safe_start, safe_end))
                    } else {
                        let full_ctrls = markup::control_spans(full_txt);
                        (slice_spans(&full_ctrls, safe_start, safe_end), Vec::new())
                    };
                    let marked = this.marked_range.as_ref().filter(|(l, _)| *l == line_idx).and_then(|(_, r)| {
                        let s = r.start.max(safe_start);
                        let e = r.end.min(safe_end);
                        (s < e).then_some((s - safe_start)..(e - safe_start))
                    });
                    let block = structure.as_ref().and_then(|s| s.block_at(line_idx)).cloned();
                    let is_folded = block.is_some() && this.folded.contains(&line_idx);
                    let line_el = EditorLineElement {
                        vis_idx,
                        line_idx,
                        slice_start: safe_start,
                        text: SharedString::from(slice_txt.to_owned()),
                        line_kind,
                        sel_span,
                        guides,
                        bracket_pairs,
                        ctrl_spans,
                        syntax_spans,
                        marked,
                        caret_col: local_caret,
                        focused,
                        word_wrap,
                        gutter_pad,
                        scroll: scroll_handle.clone(),
                        viewport_bounds: vp_bounds.clone(),
                        need_scroll_caret: need_scroll.clone(),
                        active_line_layout: active_layout.clone(),
                        visible_layouts: vis_layouts.clone(),
                    };
                    let gutter_fg = if modified {
                        success()
                    } else if is_caret_line {
                        text()
                    } else {
                        tertiary()
                    };
                    let mut gutter_el = div()
                        .absolute()
                        .left(px(scroll_x))
                        .top_0()
                        .h(px(ROW))
                        .w(px(gutter))
                        .pl(px(PAD))
                        .pr(px(4.))
                        .bg(rgb(background()))
                        .border_r_1()
                        .border_color(rgb(border()))
                        .flex()
                        .items_center()
                        .justify_end()
                        .gap(px(2.))
                        .cursor(CursorStyle::Arrow)
                        .when(is_first && modified, |d| d.child(div().text_size(px(9.)).text_color(rgb(success())).child("●")))
                        .when(is_first, |d| d.child(div().text_color(rgb(gutter_fg)).child((line_idx + 1).to_string())));
                    if has_fold {
                        let mut tri = div()
                            .id(("ed-fold", line_idx))
                            .flex_none()
                            .w(px(FOLD_W))
                            .h(px(ROW - 2.))
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded(px(3.))
                            .text_size(px(11.))
                            .text_color(rgb(if is_folded { accent_text() } else { secondary() }));
                        if is_first && block.is_some() {
                            tri = tri
                                .cursor_pointer()
                                .hover(|s| s.text_color(rgb(text())).bg(rgba(hover())))
                                .child(if is_folded { "▸" } else { "▾" })
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.toggle_fold(line_idx, cx);
                                    }),
                                );
                        }
                        gutter_el = gutter_el.child(tri);
                    }
                    let mut content_wrap = div().flex_none().pl(px(gutter_pad)).flex().items_center().child(line_el);
                    if let (true, true, Some(b)) = (is_folded, is_last, &block) {
                        let close = if b.pair { this.doc.line(b.close).trim().to_owned() } else { String::new() };
                        content_wrap = content_wrap.child(
                            div()
                                .id(("ed-unfold-pill", line_idx))
                                .flex_none()
                                .ml(px(4.))
                                .px(px(5.))
                                .rounded(px(3.))
                                .bg(rgba(hover()))
                                .hover(|s| s.bg(rgba(text_sel())))
                                .cursor_pointer()
                                .text_color(rgb(secondary()))
                                .child(format!("… {}", vnab_core::log::items(b.items, "项", "items")))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.toggle_fold(line_idx, cx);
                                    }),
                                ),
                        );
                        if !close.is_empty() {
                            content_wrap = content_wrap.child(div().flex_none().ml(px(4.)).text_color(rgb(text())).child(close));
                        }
                    }
                    let row_el = div()
                        .id(("ed-row", vis_idx))
                        .relative()
                        .h(px(ROW))
                        .flex()
                        .items_center()
                        .pr(px(PAD.max(crate::scrollbar::GUTTER)))
                        .whitespace_nowrap()
                        .font_family(MONO_FONT)
                        .text_size(px(FONT))
                        .when(is_caret_line && !hit_now && !found, |s| s.bg(rgba(hover())))
                        .when(found, |s| s.bg(rgba(0xffd60a1c)))
                        .when(hit_now, |s| s.bg(rgba(0xffd60a44)))
                        .child(content_wrap)
                        .child(gutter_el);
                    out.push(row_el.into_any_element());
                }
                out
            }),
        );
        let list = if wrapped {
            base_list.flex_1().size_full()
        } else {
            base_list.with_horizontal_sizing_behavior(ListHorizontalSizingBehavior::Unconstrained).with_width_from_item(widest).flex_1().size_full()
        };

        div()
            .id("code-editor")
            .key_context("CodeEditor")
            .track_focus(&self.focus_handle)
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .overflow_hidden()
            .bg(rgb(background()))
            .cursor(CursorStyle::IBeam)
            .on_action(cx.listener(Self::on_left))
            .on_action(cx.listener(Self::on_right))
            .on_action(cx.listener(Self::on_up))
            .on_action(cx.listener(Self::on_down))
            .on_action(cx.listener(Self::on_select_left))
            .on_action(cx.listener(Self::on_select_right))
            .on_action(cx.listener(Self::on_select_up))
            .on_action(cx.listener(Self::on_select_down))
            .on_action(cx.listener(Self::on_word_left))
            .on_action(cx.listener(Self::on_word_right))
            .on_action(cx.listener(Self::on_select_word_left))
            .on_action(cx.listener(Self::on_select_word_right))
            .on_action(cx.listener(Self::on_home))
            .on_action(cx.listener(Self::on_end))
            .on_action(cx.listener(Self::on_select_home))
            .on_action(cx.listener(Self::on_select_end))
            .on_action(cx.listener(Self::on_doc_start))
            .on_action(cx.listener(Self::on_doc_end))
            .on_action(cx.listener(Self::on_select_doc_start))
            .on_action(cx.listener(Self::on_select_doc_end))
            .on_action(cx.listener(Self::on_page_up))
            .on_action(cx.listener(Self::on_page_down))
            .on_action(cx.listener(Self::on_select_page_up))
            .on_action(cx.listener(Self::on_select_page_down))
            .on_action(cx.listener(Self::on_backspace))
            .on_action(cx.listener(Self::on_delete))
            .on_action(cx.listener(Self::on_backspace_word))
            .on_action(cx.listener(Self::on_delete_word))
            .on_action(cx.listener(Self::on_enter))
            .on_action(cx.listener(Self::on_shift_enter))
            .on_action(cx.listener(Self::on_tab))
            .on_action(cx.listener(Self::on_outdent))
            .on_action(cx.listener(Self::on_select_all))
            .on_action(cx.listener(Self::on_copy))
            .on_action(cx.listener(Self::on_cut))
            .on_action(cx.listener(Self::on_paste))
            .on_action(cx.listener(Self::on_undo))
            .on_action(cx.listener(Self::on_redo))
            .on_action(cx.listener(Self::on_escape))
            .on_mouse_down(MouseButton::Left, cx.listener(Self::on_left_down))
            .on_mouse_down(MouseButton::Right, cx.listener(Self::on_right_down))
            .child(EditorInputHost { editor: entity, viewport_bounds: self.viewport_bounds.clone(), pending_center_scroll: self.pending_center_scroll.clone() })
            .child(list)
    }
}

// ---------------------------------------------------------------------- 单元测试

#[cfg(test)]
mod tests {
    use super::*;

    fn doc(lines: &[&str]) -> EditorDoc {
        let v: Vec<String> = lines.iter().map(|s| (*s).to_owned()).collect();
        let o: Vec<Option<usize>> = (0..v.len()).map(Some).collect();
        EditorDoc::new(v.clone(), v, o)
    }

    fn p(line: usize, col: usize) -> DocPos {
        DocPos { line, col }
    }

    #[test]
    fn single_and_multiline_insert_delete() {
        let mut d = doc(&["hello", "world"]);
        d.set_cursor(p(0, 5), false);
        assert!(d.replace_selection("!", EditKind::InsertChar));
        assert_eq!(d.lines(), &["hello!", "world"]);
        assert_eq!(d.changed_count(), 1);

        // 多行选区替换。
        d.anchor = p(0, 3);
        d.head = p(1, 2);
        assert_eq!(d.selected_text(), "lo!\r\nwo");
        assert!(d.replace_selection("X", EditKind::Other));
        assert_eq!(d.lines(), &["helXrld"]);
        assert_eq!(d.head, p(0, 4));
        assert_eq!(d.changed_count(), 2, "1 edited + 1 deleted baseline line");
    }

    #[test]
    fn enter_auto_indent_and_origin_tracking() {
        let mut d = doc(&["    let x = 1;", "next"]);
        // 在第 0 列拆分：顶部新增空行标记为 `None`，原行下移并保持 `Some(0)`。
        d.set_cursor(p(0, 0), false);
        assert!(d.insert_newline());
        assert_eq!(d.lines(), &["", "    let x = 1;", "next"]);
        assert_eq!(d.origin, vec![None, Some(0), Some(1)]);
        assert_eq!(d.changed_count(), 1);
        assert!(d.is_line_modified(0));
        assert!(!d.is_line_modified(1));

        // 在列 > 0 处自动缩进换行：前半行保留 `Some(0)`，新行标记为 `None` 并继承 4 空格缩进。
        d.set_cursor(p(1, 10), false);
        assert!(d.insert_newline());
        assert_eq!(d.lines(), &["", "    let x ", "    = 1;", "next"]);
        assert_eq!(d.origin, vec![None, Some(0), None, Some(1)]);
        assert_eq!(d.head, p(2, 4));
    }

    #[test]
    fn backspace_and_delete_merge_lines_preserving_origin() {
        let mut d = doc(&["alpha", "beta", "gamma"]);
        // 第 1 行第 0 列按 Backspace 合并到第 0 行并保留 `Some(0)`。
        d.set_cursor(p(1, 0), false);
        assert!(d.backspace());
        assert_eq!(d.lines(), &["alphabeta", "gamma"]);
        assert_eq!(d.origin, vec![Some(0), Some(2)]);
        assert_eq!(d.head, p(0, 5));

        // 第 0 行行尾按 Delete 将第 1 行合并上来。
        d.end(false);
        assert!(d.delete());
        assert_eq!(d.lines(), &["alphabetagamma"]);
        assert_eq!(d.origin, vec![Some(0)]);

        // 空前导行与基线行合并时保留基线行的 `origin`。
        let mut d2 = doc(&["keep"]);
        d2.set_cursor(p(0, 0), false);
        d2.insert_newline();
        assert_eq!(d2.origin, vec![None, Some(0)]);
        d2.set_cursor(p(1, 0), false);
        d2.backspace();
        assert_eq!(d2.lines(), &["keep"]);
        assert_eq!(d2.origin, vec![Some(0)]);
        assert_eq!(d2.changed_count(), 0);
    }

    #[test]
    fn multiline_paste_crlf_and_lf() {
        let mut d = doc(&["start end"]);
        d.set_cursor(p(0, 6), false);
        assert!(d.replace_selection("one\r\ntwo\nthree\rfour", EditKind::Other));
        assert_eq!(d.lines(), &["start one", "two", "three", "fourend"]);
        assert_eq!(d.head, p(3, 4));
        assert!(d.undo());
        assert_eq!(d.lines(), &["start end"]);
        assert_eq!(d.changed_count(), 0);
    }

    #[test]
    fn word_navigation_and_smart_home_across_lines() {
        let mut d = doc(&["  foo_bar baz", "second line"]);
        d.set_cursor(p(0, 0), false);
        // 智能 Home：0 → 首个非空白字符（2）→ 0。
        d.home(false);
        assert_eq!(d.head, p(0, 2));
        d.home(false);
        assert_eq!(d.head, p(0, 0));

        // 跨行向右按词移动。
        d.move_word_right(false);
        assert_eq!(d.head, p(0, 9));
        d.move_word_right(false);
        assert_eq!(d.head, p(0, 13));
        d.move_word_right(false);
        assert_eq!(d.head, p(1, 0));

        // 跨行向左按词移动。
        d.move_word_left(false);
        assert_eq!(d.head, p(0, 13));
        d.move_word_left(false);
        assert_eq!(d.head, p(0, 10));
    }

    #[test]
    fn tab_and_shift_tab_multiline_indent_outdent() {
        let mut d = doc(&["a", "b", "c"]);
        d.anchor = p(0, 0);
        d.head = p(2, 1);
        assert!(d.indent_or_tab());
        assert_eq!(d.lines(), &["\ta", "\tb", "\tc"]);
        assert_eq!(d.origin, vec![Some(0), Some(1), Some(2)]);

        assert!(d.outdent_lines());
        assert_eq!(d.lines(), &["a", "b", "c"]);
        assert_eq!(d.changed_count(), 0);

        // 空格反缩进（最多移除 4 个前导空格）。
        let mut d2 = doc(&["    indented", "  two", "plain"]);
        d2.select_all();
        assert!(d2.outdent_lines());
        assert_eq!(d2.lines(), &["indented", "two", "plain"]);
        assert!(d2.undo());
        assert_eq!(d2.lines(), &["    indented", "  two", "plain"]);
    }

    #[test]
    fn cjk_utf8_boundary_safety_and_in_place_join() {
        let mut d = doc(&["你好世界", "日本語テスト"]);
        // 落在字符内部的字节偏移必须安全钳制到 UTF-8 字符边界。
        d.set_cursor(p(0, 2), false);
        assert_eq!(d.head, p(0, 0));
        d.move_right(false);
        assert_eq!(d.head, p(0, 3));
        d.move_right(true);
        assert_eq!(d.selected_text(), "好");
        assert_eq!(d.selected_char_count(), 1);
        assert!(d.replace_selection("呀", EditKind::Other));
        assert_eq!(d.lines(), &["你呀世界", "日本語テスト"]);

        // 校验 `origin` 追踪结果与 `join_in_place` 写回兼容。
        let breaks = crate::model::line_breaks("你好世界\n日本語テスト");
        let (lines, origin) = d.export_lines_and_origin();
        let joined = crate::model::join_in_place(&lines, &origin, &breaks).unwrap();
        assert_eq!(joined, "你呀世界\n日本語テスト");
    }

    #[test]
    fn undo_redo_coalescing_and_full_restore() {
        let mut d = doc(&["hi"]);
        let t0 = Instant::now();
        d.set_cursor(p(0, 2), false);
        // 600 ms 内的连续键入合并为单个 Undo 步骤。
        assert!(d.replace_range_at(p(0, 2), p(0, 2), " ", EditKind::InsertChar, t0));
        assert!(d.replace_range_at(p(0, 3), p(0, 3), "a", EditKind::InsertChar, t0 + Duration::from_millis(100)));
        assert!(d.replace_range_at(p(0, 4), p(0, 4), "b", EditKind::InsertChar, t0 + Duration::from_millis(200)));
        assert_eq!(d.lines(), &["hi ab"]);
        assert_eq!(d.undo.len(), 1);
        assert!(d.undo());
        assert_eq!(d.lines(), &["hi"]);
        assert!(d.redo());
        assert_eq!(d.lines(), &["hi ab"]);

        // 间隔超过 600 ms 的键入开启新的 Undo 步骤。
        let t1 = t0 + Duration::from_millis(1000);
        assert!(d.replace_range_at(p(0, 5), p(0, 5), "!", EditKind::InsertChar, t1));
        assert_eq!(d.undo.len(), 2);

        // 连续 Backspace 合并测试。
        let t2 = t1 + Duration::from_millis(1000);
        assert!(d.replace_range_at(p(0, 5), p(0, 6), "", EditKind::Backspace, t2));
        assert!(d.replace_range_at(p(0, 4), p(0, 5), "", EditKind::Backspace, t2 + Duration::from_millis(100)));
        assert_eq!(d.lines(), &["hi a"]);
        assert!(d.undo());
        assert_eq!(d.lines(), &["hi ab!"]);
        assert!(d.redo());
        assert_eq!(d.lines(), &["hi a"]);

        // 连续 Delete 合并测试。
        let t3 = t2 + Duration::from_millis(1000);
        d.set_cursor(p(0, 0), false);
        assert!(d.replace_range_at(p(0, 0), p(0, 1), "", EditKind::Delete, t3));
        assert!(d.replace_range_at(p(0, 0), p(0, 1), "", EditKind::Delete, t3 + Duration::from_millis(100)));
        assert_eq!(d.lines(), &[" a"]);
        assert!(d.undo());
        assert_eq!(d.lines(), &["hi a"]);
        assert!(d.redo());
        assert_eq!(d.lines(), &[" a"]);

        // 重置后完整还原基线内容。
        d.reset_to_base();
        assert_eq!(d.lines(), &["hi"]);
        assert!(!d.is_dirty());
        assert!(!d.can_undo());
    }

    #[test]
    fn empty_file_semantics_preserved() {
        let mut d = EditorDoc::new(Vec::new(), Vec::new(), Vec::new());
        assert_eq!(d.len(), 1);
        assert!(!d.is_dirty());
        assert_eq!(d.changed_count(), 0);
        assert_eq!(d.export_lines_and_origin(), (Vec::new(), Vec::new()));

        d.replace_selection("x", EditKind::InsertChar);
        assert!(d.is_dirty());
        assert_eq!(d.changed_count(), 1);
        assert_eq!(d.export_lines_and_origin().0, vec!["x".to_owned()]);

        d.backspace();
        assert!(!d.is_dirty());
        assert_eq!(d.export_lines_and_origin(), (Vec::new(), Vec::new()));
    }

    #[test]
    fn vertical_navigation_and_page_steps() {
        let mut d = doc(&["abcdef", "xy", "你好世界!", "0123456789"]);
        d.set_cursor(p(0, 5), false);
        // 下移到更短行时钳制到行尾，同时保留粘性列 5。
        d.move_down(false);
        assert_eq!(d.head, p(1, 2));
        // 下移到中文行时将粘性视觉列 5 映射到合法字符边界。
        d.move_down(false);
        assert_eq!(d.head.line, 2);
        assert!(d.line(2).is_char_boundary(d.head.col));
        // 再下移回长行时恢复粘性列 5。
        d.move_down(false);
        assert_eq!(d.head, p(3, 5));
        // PageUp / PageDown 扩展选区测试。
        d.page_up(10, true);
        assert_eq!(d.head, p(0, 5));
        assert_eq!(d.anchor, p(3, 5));
        d.move_up(false);
        assert_eq!(d.head, p(0, 0));
        d.page_down(10, false);
        assert_eq!(d.head, p(3, 0));
    }

    #[test]
    fn drag_modes_char_word_and_multiline_gutter() {
        let mut d = doc(&["alpha beta gamma", "delta epsilon", "zeta eta"]);
        // 跨多行反向按字符拖选（从第 2 行拖至第 0 行）。
        d.set_cursor(p(2, 4), false);
        assert!(apply_drag_selection(&mut d, DragMode::Char, p(0, 6)));
        assert_eq!(d.selected_text(), "beta gamma\r\ndelta epsilon\r\nzeta");

        // 按词拖选：双击 "beta"（6..10），向下拖至 "epsilon"（6..13），再向上拖至 "alpha"（0..5）。
        let mode = DragMode::Word { anchor_start: p(0, 6), anchor_end: p(0, 10) };
        d.anchor = p(0, 6);
        d.head = p(0, 10);
        assert!(apply_drag_selection(&mut d, mode, p(1, 9)));
        assert_eq!(d.selected_text(), "beta gamma\r\ndelta epsilon");
        assert!(apply_drag_selection(&mut d, mode, p(0, 2)));
        assert_eq!(d.selected_text(), "alpha beta");

        // 行号槽按行拖选：点击第 1 行槽，向下拖至第 2 行，再向上拖至第 0 行。
        let lmode = DragMode::Line { anchor_line: 1 };
        d.select_line(1);
        assert!(apply_drag_selection(&mut d, lmode, p(2, 0)));
        assert_eq!(d.selected_text(), "delta epsilon\r\nzeta eta");
        assert!(apply_drag_selection(&mut d, lmode, p(0, 0)));
        assert_eq!(d.selected_text(), "alpha beta gamma\r\ndelta epsilon\r\n");
    }

    #[test]
    fn line_for_origin_tracks_inserted_and_deleted_lines() {
        let mut d = doc(&["l0", "l1", "l2", "l3"]);
        assert_eq!(d.line_for_origin(2), 2);
        // 在第 0 行开头插入两行，原第 2 行顺移到第 4 行。
        d.set_cursor(p(0, 0), false);
        d.insert_newline();
        d.insert_newline();
        assert_eq!(d.line_for_origin(0), 2);
        assert_eq!(d.line_for_origin(2), 4);
        assert_eq!(d.line_for_origin(3), 5);
        // 越界原始行号安全夹紧到末行。
        assert_eq!(d.line_for_origin(999), d.len() - 1);
    }

    #[test]
    fn tool_comments_are_read_only_and_excluded_from_changed_count() {
        let mut d = doc(&["#! 贴图的位数：0 32位；1 16位", "texture_16bit = 0", "//! 译文说明", "; 原文件注释"]);
        assert!(d.is_line_protected(0));
        assert!(!d.is_line_protected(1));
        assert!(d.is_line_protected(2));
        assert!(!d.is_line_protected(3), "game-original comments must stay editable");

        // 1. 禁止直接在程序注释行输入、退格、回车。
        d.set_cursor(p(0, 3), false);
        assert!(!d.replace_selection("X", EditKind::InsertChar));
        assert!(!d.backspace());
        assert!(!d.delete());
        assert!(!d.insert_newline());
        assert_eq!(d.line(0), "#! 贴图的位数：0 32位；1 16位");

        // 2. 禁止从下一行行首退格合并进程序注释，也禁止从上一行行尾 Delete 吞并程序注释。
        d.set_cursor(p(1, 0), false);
        assert!(!d.backspace());
        d.set_cursor(p(1, d.line(1).len()), false);
        assert!(!d.delete());

        // 3. 跨行多选包含程序注释时：禁止覆盖删除，但多行缩进只缩进普通行、原样跳过受保护注释行。
        d.set_cursor(p(0, 0), false);
        d.set_cursor(p(1, 5), true);
        assert!(!d.replace_selection("boom", EditKind::Other));
        assert!(d.indent_or_tab());
        assert_eq!(d.line(0), "#! 贴图的位数：0 32位；1 16位");
        assert_eq!(d.line(1), "\ttexture_16bit = 0");
        assert!(!d.is_line_modified(0));
        assert!(d.is_line_modified(1));
        assert_eq!(d.changed_count(), 1);
        assert!(d.outdent_lines());
        assert_eq!(d.line(0), "#! 贴图的位数：0 32位；1 16位");
        assert_eq!(d.line(1), "texture_16bit = 0");
        assert_eq!(d.changed_count(), 0);
        assert!(!d.is_dirty());

        // 4. 工作区副本仅程序注释文本不同（如中英切换）时不计入修改行数。
        let base: Vec<String> = vec!["#! 中文注释".into(), "k = 1".into()];
        let cur: Vec<String> = vec!["#! English comment".into(), "k = 1".into()];
        let origin = vec![Some(0), Some(1)];
        let d2 = EditorDoc::new(base, cur, origin);
        assert_eq!(d2.changed_count(), 0);
        assert!(!d2.is_dirty());
        assert!(!d2.is_line_modified(0));
    }
}
