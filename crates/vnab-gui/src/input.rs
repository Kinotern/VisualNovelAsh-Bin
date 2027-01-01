//! 支持 IME、水平滚动与按词编辑的单行文本输入框。
//!
//! 改编自 GPUI `examples/input.rs`（Zed Industries，Apache-2.0，详见 `THIRD_PARTY_NOTICES.md`）；
//! 扩展了变更/提交/关闭事件、水平滚动跟随、按词移动与删除、双/三击选区、紧凑模式、焦点环及无 panic 路径。

use std::ops::Range;

use gpui::{
    App, Bounds, ClipboardItem, Context, CursorStyle, ElementId, ElementInputHandler, Entity, EntityInputHandler, EventEmitter, FocusHandle, Focusable,
    GlobalElementId, KeyBinding, LayoutId, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, PaintQuad, Pixels, Point, SharedString, Style, TextRun,
    UTF16Selection, UnderlineStyle, Window, actions, div, fill, point, prelude::*, px, relative, rgb, rgba, size,
};
use unicode_segmentation::*;
use zeroize::Zeroizing;

use crate::theme;

actions!(
    text_input,
    [
        Backspace,
        Delete,
        BackspaceWord,
        DeleteWord,
        Left,
        Right,
        WordLeft,
        WordRight,
        SelectLeft,
        SelectRight,
        SelectWordLeft,
        SelectWordRight,
        SelectAll,
        Home,
        End,
        SelectHome,
        SelectEnd,
        ShowCharacterPalette,
        Paste,
        Cut,
        Copy,
        Submit,
        Dismiss
    ]
);

/// 注册单行输入框快捷键（键上下文 `TextInput`）。
pub fn bind_keys(cx: &mut App) {
    let c = Some("TextInput");
    cx.bind_keys([
        KeyBinding::new("backspace", Backspace, c),
        KeyBinding::new("delete", Delete, c),
        KeyBinding::new("ctrl-backspace", BackspaceWord, c),
        KeyBinding::new("ctrl-delete", DeleteWord, c),
        KeyBinding::new("left", Left, c),
        KeyBinding::new("right", Right, c),
        KeyBinding::new("ctrl-left", WordLeft, c),
        KeyBinding::new("ctrl-right", WordRight, c),
        KeyBinding::new("shift-left", SelectLeft, c),
        KeyBinding::new("shift-right", SelectRight, c),
        KeyBinding::new("ctrl-shift-left", SelectWordLeft, c),
        KeyBinding::new("ctrl-shift-right", SelectWordRight, c),
        KeyBinding::new("ctrl-a", SelectAll, c),
        KeyBinding::new("ctrl-v", Paste, c),
        KeyBinding::new("ctrl-c", Copy, c),
        KeyBinding::new("ctrl-x", Cut, c),
        KeyBinding::new("home", Home, c),
        KeyBinding::new("end", End, c),
        KeyBinding::new("shift-home", SelectHome, c),
        KeyBinding::new("shift-end", SelectEnd, c),
        KeyBinding::new("enter", Submit, c),
        KeyBinding::new("escape", Dismiss, c),
    ]);
}

/// [`TextInput`] 派发的交互事件。
#[derive(Debug, Clone)]
pub enum InputEvent {
    Changed(String),
    Submitted(String),
    Dismissed,
    /// 右键请求打开单行输入框上下文菜单（屏幕坐标）。
    ContextMenu(Point<Pixels>),
}

/// 将字节偏移向下对齐到 `s` 中最近的 UTF-8 字符边界。
fn floor_char_boundary(s: &str, idx: usize) -> usize {
    s.floor_char_boundary(idx)
}

/// 将 `s` 中的 UTF-16 码元偏移转换为 UTF-8 字节偏移。
fn utf16_offset_to_utf8(s: &str, utf16: usize) -> usize {
    let mut utf8_offset = 0;
    let mut utf16_count = 0;
    for ch in s.chars() {
        if utf16_count >= utf16 {
            break;
        }
        utf16_count += ch.len_utf16();
        utf8_offset += ch.len_utf8();
    }
    utf8_offset
}

/// 将 `s` 中的 UTF-8 字节偏移转换为 UTF-16 码元偏移。
fn utf8_offset_to_utf16(s: &str, utf8: usize) -> usize {
    let mut utf16_offset = 0;
    let mut utf8_count = 0;
    for ch in s.chars() {
        if utf8_count >= utf8 {
            break;
        }
        utf8_count += ch.len_utf8();
        utf16_offset += ch.len_utf16();
    }
    utf16_offset
}

/// 清理粘贴文本中的 CR / LF，使其适配单行输入框。
pub(crate) fn sanitize_paste(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\r' => {
                if chars.peek() == Some(&'\n') {
                    let _ = chars.next();
                }
                out.push(' ');
            }
            '\n' => out.push(' '),
            _ => out.push(c),
        }
    }
    out
}

/// 计算 IME 在 `range_start` 插入 `new_text` 后 `content` 内的 UTF-8 选区；
/// 按平台 IME 约定，`new_selected_utf16` 相对于 `new_text` 计算。
pub(crate) fn compute_marked_selection(content: &str, range_start: usize, new_text: &str, new_selected_utf16: Option<&Range<usize>>) -> Range<usize> {
    let base = floor_char_boundary(content, range_start);
    let Some(sel) = new_selected_utf16 else {
        let end = floor_char_boundary(content, base.saturating_add(new_text.len()));
        return end..end;
    };
    let s = utf16_offset_to_utf8(new_text, sel.start);
    let e = utf16_offset_to_utf8(new_text, sel.end);
    let start = floor_char_boundary(content, base.saturating_add(s));
    let end = floor_char_boundary(content, base.saturating_add(e));
    if start <= end { start..end } else { end..start }
}

/// 计算水平滚动偏移，使光标始终保持在 `viewport_width` 可视范围内。
pub(crate) fn adjust_scroll_x(scroll_x: f32, cursor_x: f32, line_width: f32, viewport_width: f32) -> f32 {
    if viewport_width <= 0. || line_width <= viewport_width {
        return 0.;
    }
    let margin = 2.;
    let max_scroll = (line_width - viewport_width + margin).max(0.);
    let mut s = scroll_x.clamp(0., max_scroll);
    if cursor_x < s {
        s = cursor_x;
    } else if cursor_x + margin > s + viewport_width {
        s = cursor_x + margin - viewport_width;
    }
    s.clamp(0., max_scroll)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CharClass {
    Space,
    Word,
    Punct,
}

fn char_class(c: char) -> CharClass {
    if c.is_whitespace() {
        CharClass::Space
    } else if c.is_alphanumeric() || c == '_' {
        CharClass::Word
    } else {
        CharClass::Punct
    }
}

/// 查找 `offset` 之前上一个词的起始位置（Ctrl+Left / Ctrl+Backspace）。
pub(crate) fn prev_word_boundary(s: &str, offset: usize) -> usize {
    let end = floor_char_boundary(s, offset);
    if end == 0 {
        return 0;
    }
    let before = &s[..end];
    let mut it = before.char_indices().rev().peekable();
    while let Some(&(_, c)) = it.peek() {
        if char_class(c) == CharClass::Space {
            let _ = it.next();
        } else {
            break;
        }
    }
    let Some((mut pos, first)) = it.next() else {
        return 0;
    };
    let cls = char_class(first);
    for (i, c) in it {
        if char_class(c) != cls {
            break;
        }
        pos = i;
    }
    pos
}

/// 查找 `offset` 之后下一个词的结束位置（Ctrl+Right / Ctrl+Delete）。
pub(crate) fn next_word_boundary(s: &str, offset: usize) -> usize {
    let start = floor_char_boundary(s, offset);
    if start >= s.len() {
        return s.len();
    }
    let after = &s[start..];
    let mut it = after.char_indices().peekable();
    while let Some(&(_, c)) = it.peek() {
        if char_class(c) == CharClass::Space {
            let _ = it.next();
        } else {
            break;
        }
    }
    let Some((_, first)) = it.next() else {
        return s.len();
    };
    let cls = char_class(first);
    for (i, c) in it {
        if char_class(c) != cls {
            return start + i;
        }
    }
    s.len()
}

/// 获取包含 `offset` 的词范围（用于双击选词）。
pub(crate) fn word_range_at(s: &str, offset: usize) -> Range<usize> {
    if s.is_empty() {
        return 0..0;
    }
    let at = floor_char_boundary(s, offset);
    let mut target = None;
    for (i, seg) in s.split_word_bound_indices() {
        let end = i + seg.len();
        if at >= i && at < end {
            target = Some(i..end);
            break;
        }
        if at == end {
            target = Some(i..end);
        }
    }
    target.unwrap_or(0..s.len())
}

enum FieldContent {
    Plain(SharedString),
    Secret(Zeroizing<String>),
}

impl std::ops::Deref for FieldContent {
    type Target = str;

    fn deref(&self) -> &str {
        match self {
            Self::Plain(text) => text,
            Self::Secret(text) => text,
        }
    }
}

impl FieldContent {
    fn is_secret(&self) -> bool {
        matches!(self, Self::Secret(_))
    }

    fn visible(&self) -> SharedString {
        match self {
            Self::Plain(text) => text.clone(),
            Self::Secret(text) => "•".repeat(text.chars().count()).into(),
        }
    }

    fn visible_offset(&self, raw: usize) -> usize {
        if self.is_secret() { self[..floor_char_boundary(self, raw)].chars().count() * '•'.len_utf8() } else { raw }
    }

    fn raw_offset(&self, visible: usize) -> usize {
        if self.is_secret() { self.char_indices().nth(visible / '•'.len_utf8()).map_or(self.len(), |(idx, _)| idx) } else { visible }
    }

    fn replace(&mut self, range: Range<usize>, text: &str) -> bool {
        match self {
            Self::Plain(content) => *content = (content[..range.start].to_owned() + text + &content[range.end..]).into(),
            Self::Secret(content) => {
                let len = content.len().saturating_sub(range.len()).saturating_add(text.len());
                if len > 1024 || text.contains(['\r', '\n', '\0']) {
                    return false;
                }
                let mut next = Zeroizing::new(String::with_capacity(len));
                next.push_str(&content[..range.start]);
                next.push_str(text);
                next.push_str(&content[range.end..]);
                *content = next;
            }
        }
        true
    }
}

pub struct TextInput {
    focus_handle: FocusHandle,
    content: FieldContent,
    placeholder: SharedString,
    selected_range: Range<usize>,
    selection_reversed: bool,
    marked_range: Option<Range<usize>>,
    last_layout: Option<crate::preview::tabs::ExpandedShaped>,
    last_raw_content: SharedString,
    last_bounds: Option<Bounds<Pixels>>,
    scroll_x: Pixels,
    is_selecting: bool,
    mono: bool,
    compact: bool,
    invalid: bool,
}

impl EventEmitter<InputEvent> for TextInput {}

impl TextInput {
    pub fn new(placeholder: impl Into<SharedString>, cx: &mut Context<Self>) -> Self {
        Self {
            focus_handle: cx.focus_handle(),
            content: FieldContent::Plain(SharedString::default()),
            placeholder: placeholder.into(),
            selected_range: 0..0,
            selection_reversed: false,
            marked_range: None,
            last_layout: None,
            last_raw_content: SharedString::default(),
            last_bounds: None,
            scroll_x: px(0.),
            is_selecting: false,
            mono: false,
            compact: false,
            invalid: false,
        }
    }

    /// 启用等宽字体（用于脚本/代码单行编辑）。
    pub fn monospace(mut self) -> Self {
        self.mono = true;
        self
    }

    /// 启用 20px 紧凑高度（用于内联编辑与窄工具栏）。
    pub fn compact(mut self) -> Self {
        self.compact = true;
        self
    }

    pub fn masked(mut self) -> Self {
        self.content = FieldContent::Secret(Zeroizing::default());
        self
    }

    pub fn take_secret(&mut self, cx: &mut Context<Self>) -> Option<Zeroizing<String>> {
        let FieldContent::Secret(value) = &mut self.content else { return None };
        let value = std::mem::take(value);
        self.selected_range = 0..0;
        self.selection_reversed = false;
        self.marked_range = None;
        self.scroll_x = px(0.);
        cx.notify();
        Some(value)
    }

    pub fn fill_secret(&mut self, text: &str, cx: &mut Context<Self>) {
        if !self.content.is_secret() || !self.content.replace(0..self.content.len(), text) {
            return;
        }
        let end = self.content.len();
        self.selected_range = end..end;
        self.selection_reversed = false;
        self.marked_range = None;
        self.scroll_x = px(0.);
        cx.notify();
    }

    /// 输入无效时以警示色高亮边框。
    pub fn set_invalid(&mut self, invalid: bool, cx: &mut Context<Self>) {
        if self.invalid != invalid {
            self.invalid = invalid;
            cx.notify();
        }
    }

    pub fn set_text(&mut self, text: impl Into<SharedString>, cx: &mut Context<Self>) {
        let text = text.into();
        if let FieldContent::Plain(content) = &mut self.content {
            *content = text;
        } else if !self.content.replace(0..self.content.len(), &text) {
            return;
        }
        let end = self.content.len();
        self.selected_range = end..end;
        self.selection_reversed = false;
        self.marked_range = None;
        self.scroll_x = px(0.);
        cx.notify();
    }

    /// 返回当前输入的文本。
    #[must_use]
    pub fn text(&self) -> &str {
        &self.content
    }

    /// 是否有非空文本选区。
    #[must_use]
    pub fn has_selection(&self) -> bool {
        !self.selected_range.is_empty()
    }

    /// 全选（地址栏变成输入框时）。
    pub fn select_all_text(&mut self, cx: &mut Context<Self>) {
        self.selected_range = 0..self.content.len();
        self.selection_reversed = false;
        cx.notify();
    }

    /// 复制当前选区到剪贴板。
    pub fn copy_to_clipboard(&mut self, cx: &mut Context<Self>) {
        if !self.content.is_secret() && !self.selected_range.is_empty() {
            let s = floor_char_boundary(&self.content, self.selected_range.start);
            let e = floor_char_boundary(&self.content, self.selected_range.end);
            if s < e {
                cx.write_to_clipboard(ClipboardItem::new_string(self.content[s..e].to_string()));
            }
        }
    }

    /// 剪切当前选区到剪贴板。
    pub fn cut_to_clipboard(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.content.is_secret() && !self.selected_range.is_empty() {
            self.copy_to_clipboard(cx);
            self.replace_text_in_range(None, "", window, cx);
        }
    }

    /// 从剪贴板粘贴纯文本。
    pub fn paste_from_clipboard(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
            if self.content.is_secret() {
                let text = Zeroizing::new(text);
                self.replace_text_in_range(None, &text, window, cx);
            } else {
                let clean = sanitize_paste(&text);
                self.replace_text_in_range(None, &clean, window, cx);
            }
        }
    }

    /// 执行右键菜单发来的标准输入框操作。
    pub fn apply_menu_op(&mut self, op: crate::menu::TextInputOp, window: &mut Window, cx: &mut Context<Self>) {
        match op {
            crate::menu::TextInputOp::Cut => self.cut_to_clipboard(window, cx),
            crate::menu::TextInputOp::Copy => self.copy_to_clipboard(cx),
            crate::menu::TextInputOp::Paste => self.paste_from_clipboard(window, cx),
            crate::menu::TextInputOp::SelectAll => self.select_all_text(cx),
        }
    }

    pub fn set_placeholder(&mut self, text: impl Into<SharedString>, cx: &mut Context<Self>) {
        self.placeholder = text.into();
        cx.notify();
    }

    fn submit(&mut self, _: &Submit, _: &mut Window, cx: &mut Context<Self>) {
        cx.emit(InputEvent::Submitted(if self.content.is_secret() { String::new() } else { self.content.to_string() }));
    }

    fn dismiss(&mut self, _: &Dismiss, _: &mut Window, cx: &mut Context<Self>) {
        cx.emit(InputEvent::Dismissed);
    }

    fn changed(&mut self, cx: &mut Context<Self>) {
        if !self.content.is_secret() {
            cx.emit(InputEvent::Changed(self.content.to_string()));
        }
    }

    fn left(&mut self, _: &Left, _: &mut Window, cx: &mut Context<Self>) {
        if self.selected_range.is_empty() {
            self.move_to(self.previous_boundary(self.cursor_offset()), cx);
        } else {
            self.move_to(self.selected_range.start, cx);
        }
    }

    fn right(&mut self, _: &Right, _: &mut Window, cx: &mut Context<Self>) {
        if self.selected_range.is_empty() {
            self.move_to(self.next_boundary(self.selected_range.end), cx);
        } else {
            self.move_to(self.selected_range.end, cx);
        }
    }

    fn word_left(&mut self, _: &WordLeft, _: &mut Window, cx: &mut Context<Self>) {
        let to = prev_word_boundary(&self.content, self.cursor_offset());
        self.move_to(to, cx);
    }

    fn word_right(&mut self, _: &WordRight, _: &mut Window, cx: &mut Context<Self>) {
        let to = next_word_boundary(&self.content, self.cursor_offset());
        self.move_to(to, cx);
    }

    fn select_left(&mut self, _: &SelectLeft, _: &mut Window, cx: &mut Context<Self>) {
        self.select_to(self.previous_boundary(self.cursor_offset()), cx);
    }

    fn select_right(&mut self, _: &SelectRight, _: &mut Window, cx: &mut Context<Self>) {
        self.select_to(self.next_boundary(self.cursor_offset()), cx);
    }

    fn select_word_left(&mut self, _: &SelectWordLeft, _: &mut Window, cx: &mut Context<Self>) {
        self.select_to(prev_word_boundary(&self.content, self.cursor_offset()), cx);
    }

    fn select_word_right(&mut self, _: &SelectWordRight, _: &mut Window, cx: &mut Context<Self>) {
        self.select_to(next_word_boundary(&self.content, self.cursor_offset()), cx);
    }

    fn select_all(&mut self, _: &SelectAll, _: &mut Window, cx: &mut Context<Self>) {
        self.move_to(0, cx);
        self.select_to(self.content.len(), cx);
    }

    fn home(&mut self, _: &Home, _: &mut Window, cx: &mut Context<Self>) {
        self.move_to(0, cx);
    }

    fn end(&mut self, _: &End, _: &mut Window, cx: &mut Context<Self>) {
        self.move_to(self.content.len(), cx);
    }

    fn select_home(&mut self, _: &SelectHome, _: &mut Window, cx: &mut Context<Self>) {
        self.select_to(0, cx);
    }

    fn select_end(&mut self, _: &SelectEnd, _: &mut Window, cx: &mut Context<Self>) {
        self.select_to(self.content.len(), cx);
    }

    fn backspace(&mut self, _: &Backspace, window: &mut Window, cx: &mut Context<Self>) {
        if self.selected_range.is_empty() {
            self.select_to(self.previous_boundary(self.cursor_offset()), cx);
        }
        self.replace_text_in_range(None, "", window, cx);
    }

    fn delete(&mut self, _: &Delete, window: &mut Window, cx: &mut Context<Self>) {
        if self.selected_range.is_empty() {
            self.select_to(self.next_boundary(self.cursor_offset()), cx);
        }
        self.replace_text_in_range(None, "", window, cx);
    }

    fn backspace_word(&mut self, _: &BackspaceWord, window: &mut Window, cx: &mut Context<Self>) {
        if self.selected_range.is_empty() {
            self.select_to(prev_word_boundary(&self.content, self.cursor_offset()), cx);
        }
        self.replace_text_in_range(None, "", window, cx);
    }

    fn delete_word(&mut self, _: &DeleteWord, window: &mut Window, cx: &mut Context<Self>) {
        if self.selected_range.is_empty() {
            self.select_to(next_word_boundary(&self.content, self.cursor_offset()), cx);
        }
        self.replace_text_in_range(None, "", window, cx);
    }

    fn on_mouse_down(&mut self, event: &MouseDownEvent, _window: &mut Window, cx: &mut Context<Self>) {
        if event.click_count >= 3 {
            self.is_selecting = false;
            self.selected_range = 0..self.content.len();
            self.selection_reversed = false;
            cx.notify();
            return;
        }
        if event.click_count == 2 {
            self.is_selecting = false;
            let idx = self.index_for_mouse_position(event.position);
            self.selected_range = word_range_at(&self.content, idx);
            self.selection_reversed = false;
            cx.notify();
            return;
        }
        self.is_selecting = true;
        if event.modifiers.shift {
            self.select_to(self.index_for_mouse_position(event.position), cx);
        } else {
            self.move_to(self.index_for_mouse_position(event.position), cx);
        }
    }

    fn on_mouse_up(&mut self, _: &MouseUpEvent, _window: &mut Window, _: &mut Context<Self>) {
        self.is_selecting = false;
    }

    fn on_mouse_move(&mut self, event: &MouseMoveEvent, _: &mut Window, cx: &mut Context<Self>) {
        if self.is_selecting {
            self.select_to(self.index_for_mouse_position(event.position), cx);
        }
    }

    fn on_right_down(&mut self, event: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        cx.stop_propagation();
        window.focus(&self.focus_handle);
        if !self.content.is_secret() {
            cx.emit(InputEvent::ContextMenu(event.position));
        }
    }

    fn show_character_palette(&mut self, _: &ShowCharacterPalette, window: &mut Window, _: &mut Context<Self>) {
        window.show_character_palette();
    }

    fn paste(&mut self, _: &Paste, window: &mut Window, cx: &mut Context<Self>) {
        self.paste_from_clipboard(window, cx);
    }

    fn copy(&mut self, _: &Copy, _: &mut Window, cx: &mut Context<Self>) {
        self.copy_to_clipboard(cx);
    }

    fn cut(&mut self, _: &Cut, window: &mut Window, cx: &mut Context<Self>) {
        self.cut_to_clipboard(window, cx);
    }

    fn move_to(&mut self, offset: usize, cx: &mut Context<Self>) {
        let off = floor_char_boundary(&self.content, offset);
        self.selected_range = off..off;
        self.selection_reversed = false;
        cx.notify();
    }

    fn cursor_offset(&self) -> usize {
        if self.selection_reversed { self.selected_range.start } else { self.selected_range.end }
    }

    fn index_for_mouse_position(&self, position: Point<Pixels>) -> usize {
        if self.content.is_empty() {
            return 0;
        }

        let (Some(bounds), Some(line)) = (self.last_bounds.as_ref(), self.last_layout.as_ref()) else {
            return 0;
        };
        if position.y < bounds.top() {
            return 0;
        }
        if position.y > bounds.bottom() {
            return self.content.len();
        }
        floor_char_boundary(&self.content, self.content.raw_offset(line.raw_for_x(position.x - bounds.left() + self.scroll_x)))
    }

    fn select_to(&mut self, offset: usize, cx: &mut Context<Self>) {
        let offset = floor_char_boundary(&self.content, offset);
        if self.selection_reversed {
            self.selected_range.start = offset;
        } else {
            self.selected_range.end = offset;
        }
        if self.selected_range.end < self.selected_range.start {
            self.selection_reversed = !self.selection_reversed;
            self.selected_range = self.selected_range.end..self.selected_range.start;
        }
        cx.notify();
    }

    fn offset_from_utf16(&self, offset: usize) -> usize {
        utf16_offset_to_utf8(&self.content, offset)
    }

    fn offset_to_utf16(&self, offset: usize) -> usize {
        utf8_offset_to_utf16(&self.content, offset)
    }

    fn range_to_utf16(&self, range: &Range<usize>) -> Range<usize> {
        self.offset_to_utf16(range.start)..self.offset_to_utf16(range.end)
    }

    fn range_from_utf16(&self, range_utf16: &Range<usize>) -> Range<usize> {
        self.offset_from_utf16(range_utf16.start)..self.offset_from_utf16(range_utf16.end)
    }

    fn clamp_range(&self, r: Range<usize>) -> Range<usize> {
        let s = floor_char_boundary(&self.content, r.start);
        let e = floor_char_boundary(&self.content, r.end);
        if s <= e { s..e } else { e..s }
    }

    fn previous_boundary(&self, offset: usize) -> usize {
        self.content.grapheme_indices(true).rev().find_map(|(idx, _)| (idx < offset).then_some(idx)).unwrap_or(0)
    }

    fn next_boundary(&self, offset: usize) -> usize {
        self.content.grapheme_indices(true).find_map(|(idx, _)| (idx > offset).then_some(idx)).unwrap_or(self.content.len())
    }
}

impl EntityInputHandler for TextInput {
    fn text_for_range(
        &mut self, range_utf16: Range<usize>, actual_range: &mut Option<Range<usize>>, _window: &mut Window, _cx: &mut Context<Self>,
    ) -> Option<String> {
        if self.content.is_secret() {
            return None;
        }
        let range = self.clamp_range(self.range_from_utf16(&range_utf16));
        actual_range.replace(self.range_to_utf16(&range));
        Some(self.content[range].to_string())
    }

    fn selected_text_range(&mut self, _ignore_disabled_input: bool, _window: &mut Window, _cx: &mut Context<Self>) -> Option<UTF16Selection> {
        Some(UTF16Selection { range: self.range_to_utf16(&self.selected_range), reversed: self.selection_reversed })
    }

    fn marked_text_range(&self, _window: &mut Window, _cx: &mut Context<Self>) -> Option<Range<usize>> {
        self.marked_range.as_ref().map(|range| self.range_to_utf16(range))
    }

    fn unmark_text(&mut self, _window: &mut Window, _cx: &mut Context<Self>) {
        self.marked_range = None;
    }

    fn replace_text_in_range(&mut self, range_utf16: Option<Range<usize>>, new_text: &str, _: &mut Window, cx: &mut Context<Self>) {
        let range = self.clamp_range(
            range_utf16.as_ref().map(|range_utf16| self.range_from_utf16(range_utf16)).or(self.marked_range.clone()).unwrap_or(self.selected_range.clone()),
        );

        let start = range.start;
        if !self.content.replace(range, new_text) {
            return;
        }
        let end = floor_char_boundary(&self.content, start + new_text.len());
        self.selected_range = end..end;
        self.selection_reversed = false;
        self.marked_range.take();
        self.changed(cx);
        cx.notify();
    }

    fn replace_and_mark_text_in_range(
        &mut self, range_utf16: Option<Range<usize>>, new_text: &str, new_selected_range_utf16: Option<Range<usize>>, _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let range = self.clamp_range(
            range_utf16.as_ref().map(|range_utf16| self.range_from_utf16(range_utf16)).or(self.marked_range.clone()).unwrap_or(self.selected_range.clone()),
        );

        let start = range.start;
        if !self.content.replace(range, new_text) {
            return;
        }
        if !new_text.is_empty() {
            let mark_end = floor_char_boundary(&self.content, start + new_text.len());
            self.marked_range = Some(start..mark_end);
        } else {
            self.marked_range = None;
        }
        self.selected_range = compute_marked_selection(&self.content, start, new_text, new_selected_range_utf16.as_ref());
        self.selection_reversed = false;
        cx.notify();
    }

    fn bounds_for_range(&mut self, range_utf16: Range<usize>, bounds: Bounds<Pixels>, _window: &mut Window, _cx: &mut Context<Self>) -> Option<Bounds<Pixels>> {
        let last_layout = self.last_layout.as_ref()?;
        let range = self.clamp_range(self.range_from_utf16(&range_utf16));
        Some(Bounds::from_corners(
            point(bounds.left() + last_layout.x_for_raw(self.content.visible_offset(range.start)) - self.scroll_x, bounds.top()),
            point(bounds.left() + last_layout.x_for_raw(self.content.visible_offset(range.end)) - self.scroll_x, bounds.bottom()),
        ))
    }

    fn character_index_for_point(&mut self, point: gpui::Point<Pixels>, _window: &mut Window, _cx: &mut Context<Self>) -> Option<usize> {
        let line_point = self.last_bounds?.localize(&point)?;
        let last_layout = self.last_layout.as_ref()?;

        if self.last_raw_content != self.content.visible() {
            return None;
        }
        let utf8_index = last_layout.raw_index_for_x(line_point.x + self.scroll_x)?;
        Some(self.offset_to_utf16(self.content.raw_offset(utf8_index)))
    }
}

struct TextElement {
    input: Entity<TextInput>,
}

struct PrepaintState {
    line: Option<crate::preview::tabs::ExpandedShaped>,
    raw_content: SharedString,
    cursor: Option<PaintQuad>,
    selection: Option<PaintQuad>,
    scroll_x: Pixels,
}

impl IntoElement for TextElement {
    type Element = Self;

    fn into_element(self) -> Self::Element {
        self
    }
}

impl Element for TextElement {
    type RequestLayoutState = ();
    type PrepaintState = PrepaintState;

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self, _id: Option<&GlobalElementId>, _inspector_id: Option<&gpui::InspectorElementId>, window: &mut Window, cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let mut style = Style::default();
        style.size.width = relative(1.).into();
        style.size.height = window.line_height().into();
        (window.request_layout(style, [], cx), ())
    }

    fn prepaint(
        &mut self, _id: Option<&GlobalElementId>, _inspector_id: Option<&gpui::InspectorElementId>, bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState, window: &mut Window, cx: &mut App,
    ) -> Self::PrepaintState {
        let input = self.input.read(cx);
        let content = input.content.visible();
        let is_empty = content.is_empty();
        let selected_range = input.content.visible_offset(input.selected_range.start)..input.content.visible_offset(input.selected_range.end);
        let cursor_idx = input.content.visible_offset(input.cursor_offset());
        let prev_scroll = input.scroll_x;
        let style = window.text_style();

        let raw_content = content.clone();
        let (display_text, text_color) = if is_empty { (input.placeholder.clone(), gpui::Hsla::from(rgb(theme::tertiary()))) } else { (content, style.color) };
        let exp = crate::preview::tabs::ExpandedLine::from_shared(&display_text);
        let mut font = style.font();
        if input.mono {
            font.family = theme::MONO_FONT.into();
        }

        let run = TextRun { len: exp.text.len(), font, color: text_color, background_color: None, underline: None, strikethrough: None };
        let runs = if !is_empty && let Some(marked_range) = input.marked_range.as_ref() {
            let ms = floor_char_boundary(&display_text, input.content.visible_offset(marked_range.start));
            let me = floor_char_boundary(&display_text, input.content.visible_offset(marked_range.end)).max(ms);
            let mr = exp.map_range(ms..me);
            vec![
                TextRun { len: mr.start, ..run.clone() },
                TextRun { len: mr.end - mr.start, underline: Some(UnderlineStyle { color: Some(run.color), thickness: px(1.0), wavy: false }), ..run.clone() },
                TextRun { len: exp.text.len().saturating_sub(mr.end), ..run },
            ]
            .into_iter()
            .filter(|r| r.len > 0)
            .collect()
        } else {
            vec![run]
        };

        let font_size = style.font_size.to_pixels(window.rem_size());
        let shaped = window.text_system().shape_line(exp.text.clone(), font_size, &runs, None);
        let line = crate::preview::tabs::ExpandedShaped { shaped, exp };

        let cursor_pos = if is_empty { px(0.) } else { line.x_for_raw(cursor_idx) };
        let scroll_x = if is_empty {
            px(0.)
        } else {
            px(adjust_scroll_x(f32::from(prev_scroll), f32::from(cursor_pos), f32::from(line.width()), f32::from(bounds.size.width)))
        };

        let (selection, cursor) = if selected_range.is_empty() || is_empty {
            (
                None,
                Some(fill(
                    Bounds::new(point(bounds.left() + cursor_pos - scroll_x, bounds.top()), size(px(2.), bounds.bottom() - bounds.top())),
                    rgb(theme::accent()),
                )),
            )
        } else {
            (
                Some(fill(
                    Bounds::from_corners(
                        point(bounds.left() + line.x_for_raw(selected_range.start) - scroll_x, bounds.top()),
                        point(bounds.left() + line.x_for_raw(selected_range.end) - scroll_x, bounds.bottom()),
                    ),
                    rgba(theme::text_sel()),
                )),
                None,
            )
        };
        PrepaintState { line: Some(line), raw_content, cursor, selection, scroll_x }
    }

    fn paint(
        &mut self, _id: Option<&GlobalElementId>, _inspector_id: Option<&gpui::InspectorElementId>, bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState, prepaint: &mut Self::PrepaintState, window: &mut Window, cx: &mut App,
    ) {
        let focus_handle = self.input.read(cx).focus_handle.clone();
        let focused = focus_handle.is_focused(window);
        let scroll_x = prepaint.scroll_x;
        window.handle_input(&focus_handle, ElementInputHandler::new(bounds, self.input.clone()), cx);
        if focused && let Some(selection) = prepaint.selection.take() {
            window.paint_quad(selection);
        }
        let Some(line) = prepaint.line.take() else { return };
        let _ = line.paint(point(bounds.origin.x - scroll_x, bounds.origin.y), window.line_height(), window, cx);

        if focused && let Some(cursor) = prepaint.cursor.take() {
            window.paint_quad(cursor);
        }

        let raw_content = prepaint.raw_content.clone();
        self.input.update(cx, |input, _cx| {
            input.scroll_x = scroll_x;
            input.last_layout = Some(line);
            input.last_raw_content = raw_content;
            input.last_bounds = Some(bounds);
        });
    }
}

impl Render for TextInput {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let focused = self.focus_handle.is_focused(window);
        let border = if self.invalid {
            theme::danger()
        } else if focused {
            theme::accent()
        } else {
            theme::border()
        };
        let (box_h, pad_x, pad_y, lh, fs) = if self.compact { (20., 5., 1., 16., 12.5) } else { (26., 6., 3., 20., 13.) };
        div()
            .flex()
            .key_context("TextInput")
            .track_focus(&self.focus_handle(cx))
            .cursor(CursorStyle::IBeam)
            .on_action(cx.listener(Self::backspace))
            .on_action(cx.listener(Self::delete))
            .on_action(cx.listener(Self::backspace_word))
            .on_action(cx.listener(Self::delete_word))
            .on_action(cx.listener(Self::left))
            .on_action(cx.listener(Self::right))
            .on_action(cx.listener(Self::word_left))
            .on_action(cx.listener(Self::word_right))
            .on_action(cx.listener(Self::select_left))
            .on_action(cx.listener(Self::select_right))
            .on_action(cx.listener(Self::select_word_left))
            .on_action(cx.listener(Self::select_word_right))
            .on_action(cx.listener(Self::select_all))
            .on_action(cx.listener(Self::home))
            .on_action(cx.listener(Self::end))
            .on_action(cx.listener(Self::select_home))
            .on_action(cx.listener(Self::select_end))
            .on_action(cx.listener(Self::show_character_palette))
            .on_action(cx.listener(Self::paste))
            .on_action(cx.listener(Self::cut))
            .on_action(cx.listener(Self::copy))
            .on_action(cx.listener(Self::submit))
            .on_action(cx.listener(Self::dismiss))
            .on_mouse_down(MouseButton::Left, cx.listener(Self::on_mouse_down))
            .on_mouse_down(MouseButton::Right, cx.listener(Self::on_right_down))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::on_mouse_up))
            .on_mouse_up_out(MouseButton::Left, cx.listener(Self::on_mouse_up))
            .on_mouse_move(cx.listener(Self::on_mouse_move))
            .w_full()
            .line_height(px(lh))
            .text_size(px(fs))
            .text_color(rgb(theme::text()))
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_w_0()
                    .h(px(box_h))
                    .w_full()
                    .px(px(pad_x))
                    .py(px(pad_y))
                    .rounded(px(5.))
                    .bg(rgb(theme::control()))
                    .border_1()
                    .border_color(rgb(border))
                    .overflow_hidden()
                    .child(crate::touch::no_pan_overlay())
                    .child(TextElement { input: cx.entity() }),
            )
    }
}

impl Focusable for TextInput {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ime_marked_selection_maps_relative_to_new_text_and_never_panics() {
        // 在已有中文文本中间插入中日文字符与代理对 Emoji。
        let prefix = "前置";
        let new_text = "日本😀語";
        let content = format!("{prefix}{new_text}后缀");
        // UTF-16 lengths in new_text: 日(1), 本(1), 😀(2), 語(1) -> total 5.
        let sel = compute_marked_selection(&content, prefix.len(), new_text, Some(&(1..4)));
        assert_eq!(&content[sel], "本😀");

        // 越界的 UTF-16 选区必须安全钳制到字符边界。
        let clamped = compute_marked_selection(&content, prefix.len(), new_text, Some(&(0..999)));
        assert!(content.is_char_boundary(clamped.start));
        assert!(content.is_char_boundary(clamped.end));
        assert_eq!(&content[clamped], new_text);

        // 传入 None 时光标落于 `new_text` 末尾。
        let end = compute_marked_selection(&content, prefix.len(), new_text, None);
        assert_eq!(end, (prefix.len() + new_text.len())..(prefix.len() + new_text.len()));
    }

    #[test]
    fn paste_sanitizes_all_newline_forms() {
        assert_eq!(sanitize_paste("a\r\nb\nc\rd"), "a b c d");
        assert_eq!(sanitize_paste("plain"), "plain");
    }

    #[test]
    fn horizontal_scroll_tracks_cursor_in_viewport() {
        // 整行未超出视口时滚动偏移恒为 0。
        assert_eq!(adjust_scroll_x(50., 20., 80., 100.), 0.);
        // 光标越过右边界时向右滚动，并预留 2px 光标边距。
        assert_eq!(adjust_scroll_x(0., 140., 300., 100.), 42.);
        // 光标仍在可视区间内时不产生抖动。
        assert_eq!(adjust_scroll_x(42., 90., 300., 100.), 42.);
        // 光标越过左边界时向左滚动以露出光标。
        assert_eq!(adjust_scroll_x(42., 20., 300., 100.), 20.);
    }

    #[test]
    fn word_navigation_and_double_click_ranges() {
        let s = "alpha_1  beta-gamma 汉字";
        assert_eq!(next_word_boundary(s, 0), 7);
        assert_eq!(next_word_boundary(s, 7), 13);
        assert_eq!(next_word_boundary(s, 13), 14);
        assert_eq!(prev_word_boundary(s, s.len()), 20);
        assert_eq!(prev_word_boundary(s, 13), 9);
        let r = word_range_at(s, 10);
        assert_eq!(&s[r], "beta");
    }
}
#[test]
fn masked_content_preserves_unicode_offsets_without_returning_raw_text_to_paint() {
    let mut content = FieldContent::Secret(Zeroizing::new("A中🔑".to_owned()));
    assert_eq!(content.visible().as_ref(), "•••");
    assert_eq!(content.visible_offset(4), 6);
    assert_eq!(content.raw_offset(6), 4);
    assert!(!content.replace(0..0, "\n"));
    assert!(content.replace(1..4, "xy"));
    assert_eq!(content.visible().as_ref(), "••••");
    assert_eq!(&*content, "Axy🔑");
}
