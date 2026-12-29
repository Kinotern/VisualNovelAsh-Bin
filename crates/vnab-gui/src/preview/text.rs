//! 文本视图（阅读 / 表格 / 树状 / 编辑 / 十六进制 / 信息）：支持跨行与跨单元格字符级拖选
//! （边缘自动滚动、Shift 扩展、Ctrl+C 单元格 Tab 分隔、Ctrl+A 全选与右键复制/全选）、
//! 搜索（Enter / Shift+Enter、↑↓、“无匹配”、树视图自动展开命中节点）、可调列宽（双击分隔线自适应内容宽度）、
//! 斑马纹、弱化注释行，以及基于 [`CodeEditor`] 的多行自由编辑（变更行标记、放弃修改与来源横幅）。

use std::collections::HashSet;
use std::ops::Range;
use std::path::Path;
use std::rc::Rc;
use std::sync::Arc;

use anyhow::Context as _;
use gpui::{prelude::*, *};
use vnab_core::browse::{Body, Content, Table, TableKind};
use vnab_core::log::{Cat, Line};
use vnab_core::tree::Tree;

use super::editor::{CodeEditor, EditorEvent};
use super::structure::Structure;
use super::{Drag, FindPrevious, Mode, Preview, SelectAll, Source, small, tip};
use crate::app::Browser;
use crate::input::{InputEvent, TextInput};
use crate::theme::*;

/// [`Preview::marks_cache`] 滚动条标记缓存键。
pub type MarksKey = (Mode, u64, u64, bool, bool, u64, u64, u64, usize, bool, bool, usize);

/// [`Preview::wrap_cache`] 软换行布局缓存键。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WrapKey {
    mode: Mode,
    lines_rev: u64,
    json_on: bool,
    diff_on: bool,
    diff_rev: u64,
    folded_rev: u64,
    tree_open_rev: u64,
    /// 单列视图（阅读/差异）存 `[line_cols]`；多列表格/树存各列取整像素宽。
    dims: Vec<u16>,
}

/// 软换行后的一行视觉展示项（映射到逻辑行，绝不改动实际文本内容或换行符）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VisualRow {
    /// 对应 `Rows` 中的逻辑行号（`0..rows.len()`）。
    pub row: usize,
    /// 当前逻辑行内第几段软换行（`0` 为首行，带行号/折叠三角；`>0` 为视觉续行）。
    pub sub: u16,
    /// 单列文本视图（阅读 / 差异）中该视觉行对应的逻辑字节切片起点。
    pub start: u32,
    /// 单列文本视图中该视觉行对应的逻辑字节切片终点。
    pub end: u32,
}

/// 软换行视觉行映射表（按 [`WrapKey`] 缓存在 [`Preview::wrap_cache`]）。
#[derive(Debug, Clone)]
pub struct VisualMap {
    pub vrows: Vec<VisualRow>,
    /// 每个逻辑行 `r` 在 `vrows` 中首次出现的下标（长度等于 `rows.len()`）。
    pub first_vis: Vec<usize>,
    /// 表格 / 树视图各列的基础视觉列宽（树第 1 列按节点深度实时扣减缩进）。
    pub col_widths: Vec<f32>,
}

impl VisualMap {
    #[inline]
    #[must_use]
    pub fn first_vis(&self, logical_row: usize) -> usize {
        self.first_vis.get(logical_row).copied().unwrap_or_else(|| self.vrows.len().saturating_sub(1))
    }

    #[inline]
    #[must_use]
    fn cell_cols(&self, rows: &Rows, logical_row: usize, cell: usize) -> usize {
        let w = self.col_widths.get(cell).copied().unwrap_or(120.0);
        let extra = match &rows.kind {
            Kind::Tree(t, v) if cell == 1 => {
                let depth = v.get(logical_row).and_then(|&i| t.nodes.get(i)).map_or(0, |n| n.depth);
                f32::from(depth) * INDENT + INDENT
            }
            _ => 0.0,
        };
        super::wrap::cols_for_px_min((w - extra - 10.0).max(24.0), CHAR_W, 4)
    }
}

/// [`Preview::wrap_cache`] 的缓存项类型。
pub type WrapCache = (WrapKey, Arc<VisualMap>);

const ROW: f32 = 20.0;
const PAD: f32 = 8.0;
const FONT: f32 = 12.5;
/// 等宽字体单列字符宽度的粗略估算值（仅用于计算初始列宽）。
const CHAR_W: f32 = 7.6;
const INDENT: f32 = 16.0;

// ---------------------------------------------------------------------- 选区模型

/// 字符级位置：行号、行内分段（单元格）索引与段内 UTF-8 字节偏移。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Default)]
pub struct Pos {
    pub row: usize,
    pub cell: usize,
    pub idx: usize,
}

/// 从 `anchor` 到 `head` 的字符选区（支持正反向）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Sel {
    pub anchor: Pos,
    pub head: Pos,
}

impl Sel {
    #[must_use]
    pub fn at(p: Pos) -> Self {
        Self { anchor: p, head: p }
    }

    #[must_use]
    pub fn ordered(&self) -> (Pos, Pos) {
        if self.anchor <= self.head { (self.anchor, self.head) } else { (self.head, self.anchor) }
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.anchor == self.head
    }
}

/// 计算单元格 `(row, cell)` 在当前选区内的字节范围；未命中选区返回 `None`。
#[must_use]
pub fn cell_span(sel: &Sel, row: usize, cell: usize, text: &str) -> Option<Range<usize>> {
    let (a, b) = sel.ordered();
    if (row, cell) < (a.row, a.cell) || (row, cell) > (b.row, b.cell) {
        return None;
    }
    let start = if (row, cell) == (a.row, a.cell) { text.floor_char_boundary(a.idx) } else { 0 };
    let end = if (row, cell) == (b.row, b.cell) { text.floor_char_boundary(b.idx) } else { text.len() };
    Some(start..end.max(start))
}

/// 提取选区文本：同行分段以 Tab 连接，多行以 CRLF 连接。
pub fn copy_text(sel: &Sel, mut cells: impl FnMut(usize) -> Vec<String>) -> String {
    let (a, b) = sel.ordered();
    let mut rows = Vec::new();
    for r in a.row..=b.row {
        let cs = cells(r);
        let parts: Vec<&str> = cs.iter().enumerate().filter_map(|(c, t)| cell_span(sel, r, c, t).and_then(|s| t.get(s))).collect();
        rows.push(parts.join("\t"));
    }
    rows.join("\r\n")
}

/// 统计变更行数：修改行与新增行加上已删除的基线行（排除 `vnab` 工具注释行）。
#[cfg(test)]
#[must_use]
pub fn changed_count(lines: &[String], base: &[String], origin: &[Option<usize>]) -> usize {
    let mut kept = HashSet::new();
    let non_tool_base = base.iter().filter(|b| !vnab_core::text::is_tool_comment(b)).count();
    let mut changed = 0;
    for (i, l) in lines.iter().enumerate() {
        let line_is_tool = vnab_core::text::is_tool_comment(l);
        match origin.get(i).copied().flatten() {
            Some(o) => {
                if base.get(o).is_some_and(|b| vnab_core::text::is_tool_comment(b)) {
                    continue;
                }
                kept.insert(o);
                if !line_is_tool && base.get(o) != Some(l) {
                    changed += 1;
                }
            }
            None => {
                if !line_is_tool {
                    changed += 1;
                }
            }
        }
    }
    changed + non_tool_base.saturating_sub(kept.len())
}

fn line_color(k: super::markup::LineKind) -> u32 {
    match k {
        super::markup::LineKind::Normal => text(),
        super::markup::LineKind::ToolComment => tool_comment(),
        super::markup::LineKind::Comment => comment(),
        super::markup::LineKind::Directive => directive(),
    }
}

// ---------------------------------------------------------------------- update 差异视图

/// 文本 / 脚本 update 差异视图中的行种类。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiffRowKind {
    Same { new_no: usize },
    Removed { hunk: usize, first: bool, old_no: usize, new_at: usize },
    Added { hunk: usize, first: bool, new_no: usize },
    Folded { hunk: usize, added: usize, removed: usize, new_start: usize },
}

/// 差异视图中的一行。
#[derive(Debug, Clone)]
pub struct DiffRow {
    pub kind: DiffRowKind,
    pub text: String,
}

/// 按当前各红绿块折叠状态展开后的平铺差异视图。
#[derive(Debug, Clone)]
pub struct DiffView {
    pub rows: Vec<DiffRow>,
    /// 每个差异块在 `rows` 中的首行下标（无论展开还是折叠）。
    pub hunk_rows: Vec<usize>,
    /// 视觉最宽行的下标（用于可靠横向滚动）。
    pub widest: Option<usize>,
}

/// 将新版文本与 [`vnab_core::diff::TextDiff`] 按折叠集合拼出差异视图行。
#[must_use]
pub fn build_diff_view(lines: &[String], diff: &vnab_core::diff::TextDiff, folded: &HashSet<usize>) -> DiffView {
    let extra: usize = diff.hunks.iter().map(|h| h.old_lines.len()).sum();
    let mut rows = Vec::with_capacity(lines.len().saturating_add(extra));
    let mut hunk_rows = Vec::with_capacity(diff.hunks.len());
    let mut widest: Option<(usize, usize)> = None;
    let mut push = |rows: &mut Vec<DiffRow>, row: DiffRow| {
        let w = super::tabs::visual_width(&row.text);
        let idx = rows.len();
        if widest.is_none_or(|(_, bw)| w > bw) {
            widest = Some((idx, w));
        }
        rows.push(row);
    };
    let mut cur = 0usize;
    for (hi, h) in diff.hunks.iter().enumerate() {
        let start = h.new_start.min(lines.len());
        while cur < start {
            push(&mut rows, DiffRow { kind: DiffRowKind::Same { new_no: cur }, text: lines[cur].clone() });
            cur += 1;
        }
        let end = start.saturating_add(h.new_len).min(lines.len());
        let added = lines.get(start..end).map_or(0, |s| s.iter().filter(|l| !vnab_core::text::is_tool_comment(l)).count());
        let removed = h.old_lines.iter().filter(|l| !vnab_core::text::is_tool_comment(l)).count();
        hunk_rows.push(rows.len());
        if folded.contains(&hi) {
            let summary =
                trf!("已折叠第 {} 处差异（+{} / -{} 行，点击展开）", "Folded diff hunk #{} (+{} / -{} lines, click to expand)", hi + 1, added, removed);
            push(&mut rows, DiffRow { kind: DiffRowKind::Folded { hunk: hi, added, removed, new_start: start }, text: summary });
        } else {
            for (k, old) in h.old_lines.iter().enumerate() {
                push(&mut rows, DiffRow { kind: DiffRowKind::Removed { hunk: hi, first: k == 0, old_no: h.old_start + k, new_at: start }, text: old.clone() });
            }
            for (k, new_idx) in (start..end).enumerate() {
                push(
                    &mut rows,
                    DiffRow { kind: DiffRowKind::Added { hunk: hi, first: removed == 0 && k == 0, new_no: new_idx }, text: lines[new_idx].clone() },
                );
            }
        }
        cur = end;
    }
    while cur < lines.len() {
        push(&mut rows, DiffRow { kind: DiffRowKind::Same { new_no: cur }, text: lines[cur].clone() });
        cur += 1;
    }
    DiffView { rows, hunk_rows, widest: widest.map(|x| x.0) }
}

/// 缓存当前差异视图平铺行（仅在折叠修订号变化时重建）。
fn diff_view_of(p: &Preview) -> Option<Arc<DiffView>> {
    if !p.diff_on || p.json_on {
        return None;
    }
    let diff = p.content.diff.as_deref().filter(|d| !d.is_empty())?;
    let Body::Text { lines, .. } = &p.content.body else { return None };
    if let Some((rev, v)) = &*p.diff_cache.borrow()
        && *rev == p.diff_rev
    {
        return Some(v.clone());
    }
    let built = Arc::new(build_diff_view(lines, diff, &p.diff_folded));
    *p.diff_cache.borrow_mut() = Some((p.diff_rev, built.clone()));
    Some(built)
}

// ---------------------------------------------------------------------- 模式行抽象

enum Kind<'a> {
    Lines(&'a [String]),
    Diff(Arc<DiffView>),
    Hex(&'a [u8], usize),
    Table(&'a Table),
    Tree(&'a Tree, Arc<Vec<usize>>),
    None,
}

/// 统一抽象当前模式下的所有显示行、文本分段及其水平布局。
struct Rows<'a> {
    kind: Kind<'a>,
    gutter: f32,
    table_w: &'a [f32],
    tree_w: &'a [f32],
    /// 结构化文本（[`structure`]）的结构：辅助线、折叠、括号配对。
    st: Option<Arc<Structure>>,
    /// 阅读视图里有折叠着的块：看得见的行（行号）。None = 每一行都看得见。
    vis: Option<Arc<Vec<usize>>>,
    /// 折叠态下已缓存的最长可见行下标（避免每帧重扫可见行宽）。
    vis_widest: Option<usize>,
    /// 行号旁有折叠三角（阅读视图的结构化文本）。
    pub fold: bool,
    /// 当前文本 / 差异视图识别出的代码或反汇编语法类别（每帧检测一次，供阅读/差异/表格复用）。
    pub syntax: super::syntax::SyntaxLang,
}

/// 行号旁折叠三角的宽度。
const FOLD_W: f32 = 14.0;

/// 显示着的那些行的结构（缓存在预览里，按 `(是否编辑态, 是否格式化JSON, lines_rev)` 精确失效）。
fn structure_of(p: &Preview, mode: Mode, lines: &[String]) -> Option<Arc<Structure>> {
    let key = (mode == Mode::Edit, p.json_on && mode == Mode::Read, p.lines_rev);
    if let Some((k, s)) = &*p.structure.borrow()
        && *k == key
    {
        return s.clone();
    }
    let s = super::structure::analyze(lines).map(Arc::new);
    *p.structure.borrow_mut() = Some((key, s.clone()));
    s
}

/// 缓存树视图可见节点下标（按 `tree_open_rev` 失效，避免每帧整树重扫）。
fn tree_visible_of(p: &Preview, t: &Tree) -> Arc<Vec<usize>> {
    if let Some((rev, v)) = &*p.tree_vis_cache.borrow()
        && *rev == p.tree_open_rev
    {
        return v.clone();
    }
    let built = Arc::new(t.visible(&p.tree_open));
    *p.tree_vis_cache.borrow_mut() = Some((p.tree_open_rev, built.clone()));
    built
}

/// 缓存折叠阅读视图的可见行列表及其最长可见行下标（按 `(mode, json_on, lines_rev, folded_rev)` 失效）。
fn fold_visible_of(p: &Preview, mode: Mode, lines: &[String], s: &Structure) -> (Arc<Vec<usize>>, Option<usize>) {
    let key = (mode, p.json_on && mode == Mode::Read, p.lines_rev, p.folded_rev);
    if let Some((k, v, w)) = &*p.fold_vis_cache.borrow()
        && *k == key
    {
        return (v.clone(), *w);
    }
    let built = Arc::new(s.visible(&p.folded, lines.len()));
    let widest = widest_line_of(p, mode, lines, Some(built.as_slice()));
    *p.fold_vis_cache.borrow_mut() = Some((key, built.clone(), widest));
    (built, widest)
}

/// 缓存最长文本行下标与各行显示宽，供 `UniformList::with_width_from_item` 实现可靠横向滚动。
fn widest_line_of(p: &Preview, mode: Mode, lines: &[String], vis: Option<&[usize]>) -> Option<usize> {
    if lines.is_empty() {
        return None;
    }
    let key = (mode == Mode::Edit, p.json_on && mode == Mode::Read, p.lines_rev);
    let mut cache = p.widest_cache.borrow_mut();
    let widths = match &*cache {
        Some((k, w, _)) if *k == key => w,
        _ => {
            let widths: Vec<u32> = lines.iter().map(|l| super::tabs::visual_width(l) as u32).collect();
            let best = widths.iter().enumerate().max_by_key(|&(_, w)| *w).map(|(i, _)| i).unwrap_or(0);
            *cache = Some((key, widths, best));
            &cache.as_ref()?.1
        }
    };
    match vis {
        None => cache.as_ref().map(|x| x.2),
        Some(v) => v.iter().enumerate().filter_map(|(r, &l)| widths.get(l).map(|&w| (r, w))).max_by_key(|x| x.1).map(|x| x.0),
    }
}

/// 文本主视图，或分层图 / 图片（如 `.pimg` / E-mote）附带原始结构文本的结构树。
pub(super) fn tree_of(c: &Content) -> Option<&Arc<Tree>> {
    match &c.body {
        Body::Text { tree: Some(t), .. } => Some(t),
        Body::Layered(_) | Body::Image(_) => match c.merged.as_deref().map(|m| &m.body) {
            Some(Body::Text { tree: Some(t), .. }) => Some(t),
            _ => None,
        },
        _ => None,
    }
}

/// 分层图 / 图片（如 `.pimg` / E-mote）附带的原始结构文本行。
pub(super) fn aux_lines_of(c: &Content) -> Option<&[String]> {
    match (&c.body, c.merged.as_deref().map(|m| &m.body)) {
        (Body::Mesh(_) | Body::Layered(_) | Body::Image(_) | Body::Animation { .. }, Some(Body::Text { lines, .. })) if !lines.is_empty() => {
            Some(lines.as_slice())
        }
        _ => None,
    }
}

/// 文本定义文件（如 `.dref`）是否附带可切换查看的合成预览图。
pub(super) fn has_composed_image(c: &Content) -> bool {
    matches!(c.body, Body::Text { .. }) && c.merged.as_deref().and_then(|m| m.body.frames()).is_some_and(|f| !f.is_empty())
}

impl<'a> Rows<'a> {
    fn new(p: &'a Preview, mode: Mode) -> Self {
        let json = match &p.json {
            Some(Ok(j)) if p.json_on && mode == Mode::Read => Some(j.as_ref()),
            _ => None,
        };
        let diff_view = if mode == Mode::Read { diff_view_of(p) } else { None };
        let kind = match (mode, &p.content.body) {
            (Mode::Hex, _) => match &p.hex_edit {
                Some(he) => {
                    let min_rows = he.row_edit.as_ref().map_or(0, |(r, _, _)| r + 1);
                    Kind::Hex(&he.bytes, min_rows)
                }
                None => Kind::Hex(&p.content.bytes, 0),
            },
            (Mode::Edit, Body::Text { .. }) => Kind::Lines(&p.lines),
            (Mode::Read, Body::Text { .. }) if json.is_some() => Kind::Lines(json.map_or(&[][..], |j| j.lines.as_slice())),
            (Mode::Read, Body::Text { .. }) if diff_view.is_some() => match diff_view {
                Some(dv) => Kind::Diff(dv),
                None => Kind::None,
            },
            (Mode::Table, Body::Text { table: Some(t), .. }) => Kind::Table(t),
            (Mode::Tree, _) => match tree_of(&p.content) {
                Some(t) => Kind::Tree(t, tree_visible_of(p, t)),
                None => Kind::None,
            },
            (Mode::Source, Body::Mesh(_) | Body::Layered(_) | Body::Animation { .. }) => match aux_lines_of(&p.content) {
                Some(lines) => Kind::Lines(lines),
                None => Kind::None,
            },
            (_, Body::Text { lines, .. }) => Kind::Lines(lines),
            (_, Body::Info(lines)) => Kind::Lines(lines),
            _ => Kind::None,
        };
        let text_like = matches!(&p.content.body, Body::Text { .. })
            || (mode == Mode::Source && matches!(&p.content.body, Body::Mesh(_) | Body::Layered(_) | Body::Animation { .. }));
        let st = match (&kind, text_like) {
            (Kind::Lines(l), true) => structure_of(p, mode, l),
            (Kind::Diff(_), true) => match &p.content.body {
                Body::Text { lines, .. } => structure_of(p, mode, lines),
                _ => None,
            },
            _ => None,
        };
        let fold = matches!(kind, Kind::Lines(_)) && st.is_some() && matches!(mode, Mode::Read | Mode::Source);
        let (vis, vis_widest) = match (&kind, &st) {
            (Kind::Lines(l), Some(s)) if fold && !p.folded.is_empty() => {
                let (v, w) = fold_visible_of(p, mode, l, s);
                (Some(v), w)
            }
            _ => (None, None),
        };
        let gutter = match (&kind, text_like) {
            (Kind::Lines(l), true) => l.len().max(1).to_string().len() as f32 * CHAR_W + 14.0 + if fold { FOLD_W } else { 0.0 },
            (Kind::Diff(dv), true) => {
                let len = match &p.content.body {
                    Body::Text { lines, .. } => lines.len(),
                    _ => 0,
                };
                let max_no = dv.rows.len().max(len).max(1);
                max_no.to_string().len() as f32 * CHAR_W + 14.0 + FOLD_W + 14.0
            }
            _ => 0.0,
        };
        let hint = match &p.content.body {
            Body::Text { syntax, .. } => *syntax,
            _ => vnab_core::browse::TextSyntax::Auto,
        };
        let syntax = match &kind {
            Kind::Lines(l) => super::syntax::SyntaxLang::resolve(hint, &p.content.name, l, p.json_on && mode == Mode::Read),
            Kind::Diff(_) => match &p.content.body {
                Body::Text { lines, .. } => super::syntax::SyntaxLang::resolve(hint, &p.content.name, lines, false),
                _ => super::syntax::SyntaxLang::None,
            },
            _ => super::syntax::SyntaxLang::None,
        };
        Self { kind, gutter, table_w: &p.table_w, tree_w: &p.tree_w, st, vis, vis_widest, fold, syntax }
    }

    fn widest_row(&self, p: &Preview, mode: Mode) -> Option<usize> {
        match &self.kind {
            Kind::Lines(l) => {
                if self.vis.is_some() {
                    self.vis_widest
                } else {
                    widest_line_of(p, mode, l, None)
                }
            }
            Kind::Diff(dv) => dv.widest,
            Kind::Hex(b, min_rows) => (!b.is_empty() || *min_rows > 0).then_some(0),
            Kind::Table(t) => (!t.rows.is_empty()).then_some(0),
            Kind::Tree(_, v) => (!v.is_empty()).then_some(0),
            Kind::None => None,
        }
    }

    /// 第 `row` 行显示的是第几行文本（有折叠时跳过折叠着的）。
    fn line_of(&self, row: usize) -> usize {
        self.vis.as_ref().and_then(|v| v.get(row).copied()).unwrap_or(row)
    }

    /// 第 `line` 行文本在第几行显示（折叠着看不见是 None）。
    fn row_of_line(&self, line: usize) -> Option<usize> {
        match &self.vis {
            Some(v) => v.binary_search(&line).ok(),
            None => Some(line),
        }
    }

    fn len(&self) -> usize {
        match &self.kind {
            Kind::Lines(l) => self.vis.as_ref().map_or(l.len(), |v| v.len()),
            Kind::Diff(dv) => dv.rows.len(),
            Kind::Hex(b, min_rows) => b.len().div_ceil(16).max(*min_rows),
            Kind::Table(t) => t.rows.len(),
            Kind::Tree(_, v) => v.len(),
            Kind::None => 0,
        }
    }

    fn node(&self, row: usize) -> Option<usize> {
        match &self.kind {
            Kind::Tree(_, v) => v.get(row).copied(),
            Kind::Lines(_) if self.vis.is_some() => Some(self.line_of(row)),
            _ => None,
        }
    }

    fn cells(&self, row: usize) -> Vec<String> {
        match &self.kind {
            Kind::Lines(l) => l.get(self.line_of(row)).map(|s| vec![s.clone()]).unwrap_or_default(),
            Kind::Diff(dv) => dv.rows.get(row).map(|r| vec![r.text.clone()]).unwrap_or_default(),
            Kind::Hex(b, min_rows) => {
                if row < b.len().div_ceil(16).max(*min_rows) {
                    vec![crate::model::hex_row(b, row)]
                } else {
                    Vec::new()
                }
            }
            Kind::Table(t) => t.rows.get(row).map(|r| t.cells(r).into_iter().map(str::to_owned).collect()).unwrap_or_default(),
            Kind::Tree(t, v) => {
                let Some(n) = v.get(row).and_then(|&i| t.nodes.get(i)) else { return Vec::new() };
                let mut c = vec![n.ty.clone(), n.name.clone(), n.value_text()];
                if t.has_note {
                    c.push(n.note.clone());
                }
                c
            }
            Kind::None => Vec::new(),
        }
    }

    /// 返回某行各分段的水平布局 `(左边界, 宽度, 文本内偏移)`（相对列表内边距之后的行起点）。
    fn boxes(&self, row: usize) -> Vec<(f32, f32, f32)> {
        let cols = |w: &[f32], n: usize, first_text: f32| {
            let mut x = 0.0;
            (0..n)
                .map(|c| {
                    let wd = w.get(c).copied().unwrap_or(120.0);
                    let b = (x, wd, if c == 1 { first_text } else { 0.0 });
                    x += wd;
                    b
                })
                .collect()
        };
        match &self.kind {
            Kind::Lines(_) | Kind::Diff(_) | Kind::Hex(_, _) => vec![(self.gutter, f32::INFINITY, 0.0)],
            Kind::Table(t) => cols(self.table_w, t.headers().len().max(t.rows.get(row).map_or(0, |r| t.cells(r).len())), 0.0),
            Kind::Tree(t, v) => {
                let depth = v.get(row).and_then(|&i| t.nodes.get(i)).map_or(0, |n| n.depth);
                cols(self.tree_w, if t.has_note { 4 } else { 3 }, f32::from(depth) * INDENT + INDENT)
            }
            Kind::None => Vec::new(),
        }
    }
}

/// 依据当前视口 / 列宽构建或复用软换行视觉映射；关闭自动换行或 Hex / None 视图返回 None。
fn visual_map_of(p: &Preview, mode: Mode, rows: &Rows, word_wrap: bool, fallback_w: f32) -> Option<Arc<VisualMap>> {
    if !word_wrap {
        return None;
    }
    match &rows.kind {
        Kind::Hex(_, _) | Kind::None => return None,
        _ => {}
    }
    let (dims, line_cols, col_widths) = match &rows.kind {
        Kind::Lines(_) | Kind::Diff(_) => {
            let list_w = f32::from(p.scroll.0.borrow().base_handle.bounds().size.width);
            let vw = if list_w > 20.0 {
                list_w
            } else if fallback_w > 20.0 {
                fallback_w
            } else {
                640.0
            };
            let avail = (vw - rows.gutter - PAD - PAD.max(crate::scrollbar::GUTTER) - 8.0).max(80.0);
            let cols = super::wrap::cols_for_px_min(avail, CHAR_W, 12);
            (vec![cols.min(usize::from(u16::MAX)) as u16], cols, Vec::new())
        }
        Kind::Table(_) => {
            let dims: Vec<u16> = rows.table_w.iter().map(|&w| w.round().clamp(16.0, f32::from(u16::MAX)) as u16).collect();
            (dims, 0, rows.table_w.to_vec())
        }
        Kind::Tree(_, _) => {
            let dims: Vec<u16> = rows.tree_w.iter().map(|&w| w.round().clamp(16.0, f32::from(u16::MAX)) as u16).collect();
            (dims, 0, rows.tree_w.to_vec())
        }
        Kind::Hex(_, _) | Kind::None => return None,
    };
    let key = WrapKey {
        mode,
        lines_rev: p.lines_rev,
        json_on: p.json_on && mode == Mode::Read,
        diff_on: p.diff_on && !p.json_on && mode == Mode::Read,
        diff_rev: p.diff_rev,
        folded_rev: p.folded_rev,
        tree_open_rev: p.tree_open_rev,
        dims,
    };
    if let Some((k, cached)) = p.wrap_cache.borrow().as_ref()
        && *k == key
    {
        return Some(cached.clone());
    }
    let n = rows.len();
    let mut vrows = Vec::with_capacity(n);
    let mut first_vis = Vec::with_capacity(n);
    match &rows.kind {
        Kind::Lines(lines) => {
            for r in 0..n {
                first_vis.push(vrows.len());
                let txt = lines.get(rows.line_of(r)).map_or("", String::as_str);
                if txt.len() <= line_cols && !txt.as_bytes().contains(&b'\t') {
                    vrows.push(VisualRow { row: r, sub: 0, start: 0, end: txt.len().min(u32::MAX as usize) as u32 });
                } else {
                    for (sub, range) in super::wrap::wrap_ranges(txt, line_cols).into_iter().enumerate() {
                        vrows.push(VisualRow {
                            row: r,
                            sub: sub.min(usize::from(u16::MAX)) as u16,
                            start: range.start.min(u32::MAX as usize) as u32,
                            end: range.end.min(u32::MAX as usize) as u32,
                        });
                    }
                }
            }
        }
        Kind::Diff(dv) => {
            for (r, dr) in dv.rows.iter().enumerate() {
                first_vis.push(vrows.len());
                if matches!(dr.kind, DiffRowKind::Folded { .. }) || (dr.text.len() <= line_cols && !dr.text.as_bytes().contains(&b'\t')) {
                    vrows.push(VisualRow { row: r, sub: 0, start: 0, end: dr.text.len().min(u32::MAX as usize) as u32 });
                } else {
                    for (sub, range) in super::wrap::wrap_ranges(&dr.text, line_cols).into_iter().enumerate() {
                        vrows.push(VisualRow {
                            row: r,
                            sub: sub.min(usize::from(u16::MAX)) as u16,
                            start: range.start.min(u32::MAX as usize) as u32,
                            end: range.end.min(u32::MAX as usize) as u32,
                        });
                    }
                }
            }
        }
        Kind::Table(t) => {
            let col_cols: Vec<usize> = col_widths.iter().map(|&w| super::wrap::cols_for_px_min((w - 10.0).max(24.0), CHAR_W, 4)).collect();
            for (r, row) in t.rows.iter().enumerate() {
                first_vis.push(vrows.len());
                let mut subs = 1usize;
                for (c, cell) in t.cells(row).into_iter().enumerate() {
                    let cols = col_cols.get(c).copied().unwrap_or(12);
                    subs = subs.max(super::wrap::wrap_count(cell, cols));
                }
                let subs = subs.min(usize::from(u16::MAX));
                for sub in 0..subs {
                    vrows.push(VisualRow { row: r, sub: sub as u16, start: 0, end: 0 });
                }
            }
        }
        Kind::Tree(t, vis) => {
            let col_cols: Vec<usize> = col_widths.iter().map(|&w| super::wrap::cols_for_px_min((w - 10.0).max(24.0), CHAR_W, 4)).collect();
            for (r, &ni) in vis.iter().enumerate() {
                first_vis.push(vrows.len());
                let mut subs = 1usize;
                if let Some(node) = t.nodes.get(ni) {
                    let c0 = col_cols.first().copied().unwrap_or(12);
                    let w1 = col_widths.get(1).copied().unwrap_or(200.0);
                    let extra1 = f32::from(node.depth) * INDENT + INDENT;
                    let c1 = super::wrap::cols_for_px_min((w1 - extra1 - 10.0).max(24.0), CHAR_W, 4);
                    let c2 = col_cols.get(2).copied().unwrap_or(24);
                    subs = subs
                        .max(super::wrap::wrap_count(&node.ty, c0))
                        .max(super::wrap::wrap_count(&node.name, c1))
                        .max(super::wrap::wrap_count(&node.value_text(), c2));
                    if t.has_note {
                        let c3 = col_cols.get(3).copied().unwrap_or(24);
                        subs = subs.max(super::wrap::wrap_count(&node.note, c3));
                    }
                }
                let subs = subs.min(usize::from(u16::MAX));
                for sub in 0..subs {
                    vrows.push(VisualRow { row: r, sub: sub as u16, start: 0, end: 0 });
                }
            }
        }
        Kind::Hex(_, _) | Kind::None => return None,
    }
    let built = Arc::new(VisualMap { vrows, first_vis, col_widths });
    *p.wrap_cache.borrow_mut() = Some((key, built.clone()));
    Some(built)
}

/// 将逻辑行下标换算为当前视觉滚动列表中的行下标（开启自动换行时映射到该逻辑行首段视觉行）。
pub fn visual_row_of(p: &Preview, mode: Mode, word_wrap: bool, fallback_w: f32, logical_row: usize) -> usize {
    let rows = Rows::new(p, mode);
    match visual_map_of(p, mode, &rows, word_wrap, fallback_w) {
        Some(vm) => vm.first_vis(logical_row),
        None => logical_row,
    }
}

// ---------------------------------------------------------------------- 初始化与保存

/// 剥离路径缓存键末尾的 `@<digits>` 修改时间后缀（如 `C:\...\a.txt@173000000` → `C:\...\a.txt`）。
#[must_use]
pub fn strip_mtime_suffix(key: &str) -> &str {
    match key.rsplit_once('@') {
        Some((base, digits)) if !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()) => base,
        _ => key,
    }
}

/// 后台解码线程预读的编辑模式初始化数据（行内容、来源、原地换行表、末尾换行与 UTF-8 BOM）。
#[derive(Debug, Clone)]
pub struct EditInit {
    pub lines: Vec<String>,
    pub source: Source,
    pub breaks: Vec<String>,
    pub trailing_nl: bool,
    pub has_bom: bool,
}

/// 判断 `Source::Original` 原文是否以换行结尾（二进制脚本/数据表反汇编文件统一视为有末尾换行）。
fn detect_original_trailing_nl(bytes: &[u8], lines: &[String]) -> bool {
    if lines.is_empty() {
        return false;
    }
    if bytes.starts_with(b"\xFF\xFE") {
        return bytes.ends_with(&[0x0A, 0x00]);
    }
    if let Ok(s) = std::str::from_utf8(bytes) {
        return s.ends_with('\n');
    }
    if !bytes.is_empty() && !bytes.iter().any(|&b| b < 0x20 && !matches!(b, b'\r' | b'\n' | b'\t' | 0x1A)) {
        return bytes.ends_with(b"\n");
    }
    true
}

/// 拼接工作区副本 / 原文编辑结果（保留是否带 UTF-8 BOM 以及末尾是否有换行，绝不凭空多加或吞掉末尾空行）。
#[must_use]
pub fn join_work_copy(lines: &[String], trailing_nl: bool, has_bom: bool) -> String {
    let mut out = String::new();
    if has_bom {
        out.push('\u{feff}');
    }
    if lines.is_empty() {
        return out;
    }
    out.push_str(&lines.join("\r\n"));
    if trailing_nl {
        out.push_str("\r\n");
    }
    out
}

/// 读取编辑模式初始行：若存在工作副本则加载之，否则使用正文；就地编辑同时记录原文件逐行换行符
/// （[`crate::model::line_breaks`]）。仅工作副本不存在时回退原文；副本不可读或非 UTF-8 则报错并拒绝编辑，防止误覆盖。
pub fn edit_lines(c: &Content, loc: Option<&vnab_core::browse::Loc>) -> anyhow::Result<EditInit> {
    let Body::Text { lines, .. } = &c.body else {
        return Ok(EditInit { lines: Vec::new(), source: Source::Original, breaks: Vec::new(), trailing_nl: false, has_bom: false });
    };
    let Some(e) = &c.edit else {
        return Ok(EditInit {
            lines: lines.clone(),
            source: Source::Original,
            breaks: Vec::new(),
            trailing_nl: detect_original_trailing_nl(&c.bytes, lines),
            has_bom: false,
        });
    };
    if e.is_embedded() {
        // PE 内嵌文件的 `e.saved` 指向输出的可执行文件（二进制），正文已由引擎优先从已修改 exe 读回，不能按 UTF-8 直接读磁盘文件。
        let source = if e.saved.is_file() { Source::WorkCopy(e.saved.clone()) } else { Source::Original };
        return Ok(EditInit { lines: lines.clone(), source, breaks: Vec::new(), trailing_nl: detect_original_trailing_nl(&c.bytes, lines), has_bom: false });
    }
    let in_place = loc.is_some_and(|l| matches!(l, vnab_core::browse::Loc::Path(p) if p == &e.saved)) || Path::new(strip_mtime_suffix(&c.key)) == e.saved;
    if in_place {
        let text = std::str::from_utf8(&c.bytes).context(tr!("这个文件不是 UTF-8", "This file is not UTF-8"))?;
        let (has_bom, body) = match text.strip_prefix('\u{feff}') {
            Some(rest) => (true, rest),
            None => (false, text),
        };
        let breaks = crate::model::line_breaks(body);
        let trailing_nl = body.ends_with('\n');
        return Ok(EditInit { lines: body.lines().map(str::to_owned).collect(), source: Source::InPlace, breaks, trailing_nl, has_bom });
    }
    let b = match std::fs::read(&e.saved) {
        Ok(b) => b,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return Ok(EditInit {
                lines: lines.clone(),
                source: Source::Original,
                breaks: Vec::new(),
                trailing_nl: detect_original_trailing_nl(&c.bytes, lines),
                has_bom: false,
            });
        }
        Err(err) => return Err(anyhow::Error::new(err).context(trf!("无法读取工作区副本 {}", "Cannot read the work copy {}", e.saved.display()))),
    };
    let t = String::from_utf8(b).context(trf!("工作区副本 {} 不是 UTF-8", "The work copy {} is not UTF-8", e.saved.display()))?;
    let (has_bom, body) = match t.strip_prefix('\u{feff}') {
        Some(rest) => (true, rest),
        None => (false, t.as_str()),
    };
    let trailing_nl = body.ends_with('\n');
    Ok(EditInit { lines: body.lines().map(str::to_owned).collect(), source: Source::WorkCopy(e.saved.clone()), breaks: Vec::new(), trailing_nl, has_bom })
}

/// 提取预览内容的纯文本行（拒绝编辑时供只读展示）。
#[must_use]
pub fn edit_lines_plain(c: &Content) -> Vec<String> {
    match &c.body {
        Body::Text { lines, .. } => lines.clone(),
        _ => Vec::new(),
    }
}

/// 序列化待保存的编辑文本：就地编辑按原文件逐行换行符与 BOM 写回；
/// 工作副本（供引擎回封）统一使用 CRLF 并保留末尾换行与 BOM。
pub fn saved_text(p: &super::Preview) -> anyhow::Result<String> {
    if let Some(e) = &p.edit_error {
        anyhow::bail!("{}", trf!("不能保存：{e}", "Cannot save: {e}"));
    }
    match p.source {
        Source::InPlace => {
            let joined = crate::model::join_in_place(&p.lines, &p.origin, &p.breaks)?;
            if p.has_bom { Ok(format!("\u{feff}{joined}")) } else { Ok(joined) }
        }
        _ => Ok(join_work_copy(&p.lines, p.trailing_nl, p.has_bom)),
    }
}

/// 同步已落盘的编辑基线（普通保存、Ctrl+S、未保存切换弹窗与后台回编成功后统一调用）。
pub fn mark_saved(p: &mut Preview, saved: &Path, text: &str, cx: &mut App) {
    p.base = p.lines.clone();
    p.origin = (0..p.lines.len()).map(Some).collect();
    let (has_bom, body) = match text.strip_prefix('\u{feff}') {
        Some(rest) => (true, rest),
        None => (false, text),
    };
    p.has_bom = has_bom;
    p.trailing_nl = body.ends_with('\n');
    if matches!(p.source, Source::InPlace) {
        p.breaks = crate::model::line_breaks(body);
    } else {
        p.source = Source::WorkCopy(saved.to_path_buf());
    }
    p.dirty = false;
    p.changed_lines = 0;
    if let Some(ed) = p.editor.clone() {
        ed.update(cx, |e, cx| e.mark_saved(cx));
    }
}

/// 默认展开树状视图中首个非文件头的顶层分组。
pub fn default_open(t: &Tree, open: &mut HashSet<usize>) {
    let tops: Vec<usize> = t.nodes.iter().enumerate().filter(|(_, n)| n.depth == 0).map(|(i, _)| i).collect();
    let pick = tops.iter().copied().find(|&i| t.nodes.get(i).is_some_and(|n| n.ty != "header")).or_else(|| tops.first().copied());
    if let Some(i) = pick
        && t.nodes.get(i).is_some_and(|n| n.end > i + 1)
    {
        open.insert(i);
    }
}

/// 计算表格初始列宽：五列脚本表采用固定宽度，通用网格按内容测算。
#[must_use]
pub fn table_widths(t: &Table) -> Vec<f32> {
    if t.kind != TableKind::Grid {
        return vec![84., 128., 148., 360., 600.];
    }
    let mut cols: Vec<usize> = t.columns.iter().map(|h| super::tabs::visual_width(h)).collect();
    for r in t.rows.iter().take(300) {
        for (c, cell) in r.cells.iter().enumerate() {
            let w = super::tabs::visual_width(cell);
            match cols.get_mut(c) {
                Some(x) => *x = (*x).max(w),
                None => cols.push(w),
            }
        }
    }
    cols.iter().map(|&w| (w as f32 * CHAR_W + 16.).clamp(56., 620.)).collect()
}

#[must_use]
pub fn tree_widths(t: &Tree) -> Vec<f32> {
    let mut w = vec![110., 260., 340.];
    if t.has_note {
        w.push(500.);
    }
    w
}

// ---------------------------------------------------------------------- 坐标命中测试

fn shape(text: &str, window: &Window) -> Option<super::tabs::ExpandedShaped> {
    if text.is_empty() {
        return None;
    }
    let exp = super::tabs::ExpandedLine::new(text);
    let run = TextRun { len: exp.text.len(), font: font(MONO_FONT), color: black(), background_color: None, underline: None, strikethrough: None };
    let shaped = window.text_system().shape_line(exp.text.clone(), px(FONT), &[run], None);
    Some(super::tabs::ExpandedShaped { shaped, exp })
}

/// 是否点在可见文字范围内（不含左侧行号栏与行尾之后的大片空白）。
fn click_on_text(local_x: f32, text_width: f32) -> bool {
    local_x > 0.0 && text_width > 0.0 && local_x <= text_width + CHAR_W * 0.5
}

#[derive(Clone, Copy)]
struct Hit {
    pos: Pos,
    /// 点在可见文字范围内（不含左侧行号栏与行尾/空列大片空白）。
    on_text: bool,
    /// 点在有效数据行上（不含表头上方与末行下方的空白区）。
    in_row: bool,
}

/// 将窗口坐标映射为字符位置（钳制到有效行内），并标明是否直接落在文本或行区域内。
fn hit_detail(p: &Preview, mode: Mode, word_wrap: bool, pos: Point<Pixels>, window: &Window) -> Option<Hit> {
    let rows = Rows::new(p, mode);
    let n = rows.len();
    if n == 0 {
        return None;
    }
    let (b, off) = {
        let st = p.scroll.0.borrow();
        (st.base_handle.bounds(), st.base_handle.offset())
    };
    let y = f32::from(pos.y - b.top() - off.y);
    let x = f32::from(pos.x - b.left() - off.x) - PAD;
    if y < 0.0 {
        return Some(Hit { pos: Pos::default(), on_text: false, in_row: false });
    }
    let vmap = visual_map_of(p, mode, &rows, word_wrap, 0.0);
    let vrow_idx = (y / ROW).floor() as usize;
    let (row, vr_opt) = match &vmap {
        Some(vm) => {
            if vrow_idx >= vm.vrows.len() {
                let last = n - 1;
                let cells = rows.cells(last);
                let c = cells.len().saturating_sub(1);
                return Some(Hit { pos: Pos { row: last, cell: c, idx: cells.get(c).map_or(0, String::len) }, on_text: false, in_row: false });
            }
            let vr = vm.vrows[vrow_idx];
            (vr.row, Some(vr))
        }
        None => {
            if vrow_idx >= n {
                let last = n - 1;
                let cells = rows.cells(last);
                let c = cells.len().saturating_sub(1);
                return Some(Hit { pos: Pos { row: last, cell: c, idx: cells.get(c).map_or(0, String::len) }, on_text: false, in_row: false });
            }
            (vrow_idx, None)
        }
    };
    let cells = rows.cells(row);
    let boxes = rows.boxes(row);
    let c = boxes.iter().rposition(|&(l, _, _)| l <= x).unwrap_or(0).min(cells.len().saturating_sub(1));
    let full_text = cells.get(c).map_or("", String::as_str);
    let (left, _, tx) = boxes.get(c).copied().unwrap_or((0.0, 0.0, 0.0));
    let local = x - left - tx;
    let slice_range: Option<Range<usize>> = match (&vmap, vr_opt, &rows.kind) {
        (Some(_), Some(vr), Kind::Lines(_) | Kind::Diff(_)) => {
            let s = (vr.start as usize).min(full_text.len());
            let e = (vr.end as usize).clamp(s, full_text.len());
            Some(s..e)
        }
        (Some(vm), Some(vr), Kind::Table(_) | Kind::Tree(_, _)) => {
            let cols = vm.cell_cols(&rows, row, c);
            super::wrap::wrap_ranges(full_text, cols).into_iter().nth(usize::from(vr.sub))
        }
        _ => Some(0..full_text.len()),
    };
    let (idx, on_text) = match slice_range {
        None => (full_text.len(), false),
        Some(r) => {
            let slice = full_text.get(r.clone()).unwrap_or_default();
            if local <= 0.0 {
                (r.start, false)
            } else if let Some(shaped) = shape(slice, window) {
                let rel = shaped.raw_for_x(px(local));
                (r.start + rel, click_on_text(local, f32::from(shaped.width())))
            } else {
                (r.start, false)
            }
        }
    };
    Some(Hit { pos: Pos { row, cell: c, idx: full_text.floor_char_boundary(idx) }, on_text, in_row: true })
}

/// 将窗口坐标映射为字符位置（钳制到有效行内）。
fn hit(p: &Preview, mode: Mode, word_wrap: bool, pos: Point<Pixels>, window: &Window) -> Option<Pos> {
    hit_detail(p, mode, word_wrap, pos, window).map(|h| h.pos)
}

pub fn drag_to(p: &mut Preview, mode: Mode, word_wrap: bool, pos: Point<Pixels>, window: &Window) {
    let Some(Drag::Text { down, moved, clicks, .. }) = p.drag else { return };
    let moved = moved || (f32::from(pos.x - down.x)).abs() + (f32::from(pos.y - down.y)).abs() > 3.0;
    p.drag = Some(Drag::Text { down, moved, last: pos, clicks });
    if moved
        && let Some(h) = hit(p, mode, word_wrap, pos, window)
        && let Some(s) = &mut p.sel
    {
        s.head = h;
    }
}

/// 拖选超出视口上下边界时自动滚动并延伸选区；返回是否实际发生了滚动。
pub fn autoscroll(p: &mut Preview, mode: Mode, word_wrap: bool) -> bool {
    let Some(Drag::Text { last, moved: true, .. }) = p.drag else { return false };
    let (handle, b) = {
        let st = p.scroll.0.borrow();
        (st.base_handle.clone(), st.base_handle.bounds())
    };
    let (top, bottom) = (f32::from(b.top()), f32::from(b.bottom()));
    let y = f32::from(last.y);
    let dy = if y < top {
        ((top - y) / 20.0).clamp(1.0, 4.0) * ROW
    } else if y > bottom {
        -((y - bottom) / 20.0).clamp(1.0, 4.0) * ROW
    } else {
        return false;
    };
    let off = handle.offset();
    let max = f32::from(handle.max_offset().height);
    let ny = (f32::from(off.y) + dy).clamp(-max, 0.0);
    handle.set_offset(point(off.x, px(ny)));
    let rows = Rows::new(p, mode);
    let n = rows.len();
    if n == 0 {
        return true;
    }
    let vmap = visual_map_of(p, mode, &rows, word_wrap, 0.0);
    let vn = vmap.as_ref().map_or(n, |vm| vm.vrows.len());
    if vn == 0 {
        return true;
    }
    let head = if dy > 0.0 {
        let vr_idx = ((-ny) / ROW).floor().max(0.0) as usize;
        let vr_idx = vr_idx.min(vn - 1);
        match &vmap {
            Some(vm) => {
                let vr = vm.vrows[vr_idx];
                Pos { row: vr.row, cell: 0, idx: if matches!(rows.kind, Kind::Lines(_) | Kind::Diff(_)) { vr.start as usize } else { 0 } }
            }
            None => Pos { row: vr_idx, cell: 0, idx: 0 },
        }
    } else {
        let vr_idx = (((-ny) + f32::from(b.size.height)) / ROW).floor() as usize;
        let vr_idx = vr_idx.min(vn - 1);
        match &vmap {
            Some(vm) => {
                let vr = vm.vrows[vr_idx];
                if matches!(rows.kind, Kind::Lines(_) | Kind::Diff(_)) {
                    Pos { row: vr.row, cell: 0, idx: vr.end as usize }
                } else {
                    let cells = rows.cells(vr.row);
                    let c = cells.len().saturating_sub(1);
                    Pos { row: vr.row, cell: c, idx: cells.get(c).map_or(0, String::len) }
                }
            }
            None => {
                let cells = rows.cells(vr_idx);
                let c = cells.len().saturating_sub(1);
                Pos { row: vr_idx, cell: c, idx: cells.get(c).map_or(0, String::len) }
            }
        }
    };
    if let Some(s) = &mut p.sel {
        s.head = head;
    }
    true
}

pub fn drag_done(this: &mut Browser, _pos: Point<Pixels>, moved: bool, clicks: usize, window: &mut Window, cx: &mut Context<Browser>) {
    if moved || clicks != 1 {
        return;
    }
    let Some(row) = this.preview.as_ref().and_then(|p| p.sel).map(|s| s.head.row) else { return };
    if this.mode == Mode::Hex && this.preview.as_ref().is_some_and(|p| p.hex_edit.is_some()) {
        start_hex_row_edit(this, row, window, cx);
    }
}

fn mouse_down(this: &mut Browser, ev: &MouseDownEvent, window: &mut Window, cx: &mut Context<Browser>) {
    cx.stop_propagation();
    this.copy_target = crate::app::CopyTarget::Preview;
    if this.has_popups() {
        this.close_all_popups();
    }
    let mode = this.mode;
    let hex_editing = this.preview.as_ref().and_then(|p| p.hex_edit.as_ref()).and_then(|h| h.row_edit.as_ref()).map(|(r, _, _)| *r);
    let Some(p) = &mut this.preview else { return };
    p.props.clear_selection();
    window.focus(&p.focus);
    let Some(hit) = hit_detail(p, mode, true, ev.position, window) else { return };
    let pos = hit.pos;
    if mode == Mode::Hex && hex_editing == Some(pos.row) {
        return;
    }
    if ev.click_count >= 3 {
        if !hit.on_text {
            p.sel = Some(Sel::at(pos));
            p.drag = None;
            cx.notify();
            return;
        }
        let rows = Rows::new(p, mode);
        let cells = rows.cells(pos.row);
        let last_c = cells.len().saturating_sub(1);
        let end = cells.get(last_c).map_or(0, String::len);
        p.sel = Some(Sel { anchor: Pos { row: pos.row, cell: 0, idx: 0 }, head: Pos { row: pos.row, cell: last_c, idx: end } });
        p.drag = None;
        cx.notify();
        return;
    }
    if ev.click_count == 2 {
        let allow = match mode {
            Mode::Table | Mode::Tree => hit.in_row,
            _ => hit.on_text,
        };
        if allow {
            double_click(this, hit, window, cx);
        } else {
            p.sel = Some(Sel::at(pos));
            p.drag = None;
        }
        cx.notify();
        return;
    }
    match (ev.modifiers.shift, &mut p.sel) {
        (true, Some(s)) => s.head = pos,
        _ => p.sel = Some(Sel::at(pos)),
    }
    p.drag = Some(Drag::Text { down: ev.position, moved: false, last: ev.position, clicks: ev.click_count });
    cx.notify();
}

fn right_click(this: &mut Browser, ev: &MouseDownEvent, window: &mut Window, cx: &mut Context<Browser>) {
    cx.stop_propagation();
    let mode = this.mode;
    let Some(p) = &this.preview else { return };
    let mut tctx = crate::menu::TextMenuCtx {
        has_selection: p.sel.is_some_and(|s| !s.is_empty()),
        is_diff: false,
        has_fold: false,
        is_tree: mode == Mode::Tree && tree_of(&p.content).is_some(),
        tree_toggle_node: None,
        json_toggle: (mode == Mode::Read && p.json.is_some()).then_some(p.json_on),
    };
    if mode == Mode::Read {
        let rows_cur = Rows::new(p, mode);
        if matches!(rows_cur.kind, Kind::Diff(_)) {
            tctx.is_diff = true;
        } else if rows_cur.fold {
            tctx.has_fold = true;
        }
    }
    if tctx.is_tree
        && let Some(t) = tree_of(&p.content)
    {
        let rows = Rows::new(p, mode);
        if let Some(i) = hit(p, mode, true, ev.position, window).and_then(|h| rows.node(h.row))
            && t.nodes.get(i).is_some_and(|n| n.container(i))
        {
            tctx.tree_toggle_node = Some((i, p.tree_open.contains(&i)));
        }
    }
    let pctx = super::menu_ctx(p);
    let model = crate::menu::registry::build_preview_text_menu(&pctx, tctx);
    this.open_context_menu("preview-text-menu", crate::menu::MenuAnchor::Cursor(ev.position), model, cx);
}

fn select_word_at(p: &mut Preview, mode: Mode, pos: Pos) {
    let rows = Rows::new(p, mode);
    let cells = rows.cells(pos.row);
    let Some(txt) = cells.get(pos.cell) else { return };
    let r = crate::input::word_range_at(txt, pos.idx);
    p.sel = Some(Sel { anchor: Pos { row: pos.row, cell: pos.cell, idx: r.start }, head: Pos { row: pos.row, cell: pos.cell, idx: r.end } });
    p.drag = None;
}

fn double_click(this: &mut Browser, hit: Hit, window: &mut Window, cx: &mut Context<Browser>) {
    let mode = this.mode;
    let pos = hit.pos;
    let row = pos.row;
    let Some(p) = &mut this.preview else { return };
    // 阅读 / 文本 / Hex 视图双击选词（不强切编辑模式）。
    if matches!(mode, Mode::Read | Mode::Source | Mode::Hex) {
        select_word_at(p, mode, pos);
        return;
    }
    let editable = p.content.edit.is_some() && p.edit_error.is_none();
    let line = match mode {
        Mode::Tree => {
            let Some(t) = tree_of(&p.content) else { return };
            let Some(i) = Rows::new(p, mode).node(row) else { return };
            if t.nodes.get(i).is_some_and(|n| n.container(i)) {
                toggle_node(this, i);
                return;
            }
            t.nodes.get(i).and_then(|n| n.line)
        }
        Mode::Table => match &p.content.body {
            Body::Text { table: Some(t), .. } => t.rows.get(row).map(|r| r.line),
            _ => None,
        },
        _ => None,
    };
    if let (true, Some(line)) = (editable, line) {
        this.mode = Mode::Edit;
        if let Some(p) = &mut this.preview {
            p.sel = None;
        }
        let target_line = if let Some(ed) = ensure_editor(this, cx) {
            let mapped = ed.read(cx).doc().line_for_origin(line);
            ed.update(cx, |e, cx| e.jump_to_line(mapped, cx));
            window.focus(&ed.read(cx).focus_handle(cx));
            mapped
        } else {
            line
        };
        sync_edit_hits(this, target_line, cx);
    } else if hit.on_text
        && let Some(p) = &mut this.preview
    {
        select_word_at(p, mode, pos);
    }
}

// ---------------------------------------------------------------------- 选区与搜索命令

/// 获取当前模式下的选中文本。
#[must_use]
pub fn selection_text(p: &Preview, mode: Mode) -> Option<String> {
    let sel = p.sel.filter(|s| !s.is_empty())?;
    let rows = Rows::new(p, mode);
    let t = copy_text(&sel, |r| rows.cells(r));
    (!t.is_empty()).then_some(t)
}

pub fn select_all(this: &mut Browser) {
    let mode = this.mode;
    let Some(p) = &mut this.preview else { return };
    let rows = Rows::new(p, mode);
    let n = rows.len();
    if n == 0 {
        return;
    }
    let cells = rows.cells(n - 1);
    let c = cells.len().saturating_sub(1);
    let end = Pos { row: n - 1, cell: c, idx: cells.get(c).map_or(0, String::len) };
    p.sel = Some(Sel { anchor: Pos::default(), head: end });
}

pub fn toggle_node(this: &mut Browser, i: usize) {
    if let Some(p) = &mut this.preview {
        if !p.tree_open.remove(&i) {
            p.tree_open.insert(i);
        }
        p.tree_open_rev = p.tree_open_rev.wrapping_add(1);
    }
}

pub fn expand_all(this: &mut Browser, open: bool) {
    let mode = this.mode;
    let Some(p) = &mut this.preview else { return };
    if matches!(mode, Mode::Read | Mode::Source) {
        if mode == Mode::Read
            && p.diff_on
            && !p.json_on
            && let Some(diff) = p.content.diff.as_deref()
            && !diff.is_empty()
        {
            p.diff_folded = if open { HashSet::new() } else { (0..diff.hunks.len()).collect() };
            p.diff_rev = p.diff_rev.wrapping_add(1);
            *p.diff_cache.borrow_mut() = None;
            p.hits_key = None;
            p.sel = None;
            return;
        }
        // 结构化文本：全部展开 / 全部折叠块。
        let st = Rows::new(p, mode).st;
        if let Some(st) = st {
            p.folded = if open { HashSet::new() } else { st.blocks.iter().map(|b| b.open).collect() };
            p.folded_rev = p.folded_rev.wrapping_add(1);
            p.sel = None;
        }
        return;
    }
    let Some(t) = tree_of(&p.content) else { return };
    p.tree_open = if open { t.nodes.iter().enumerate().filter(|(i, n)| n.end > i + 1).map(|(i, _)| i).collect() } else { HashSet::new() };
    p.tree_open_rev = p.tree_open_rev.wrapping_add(1);
    p.sel = None;
}

/// 折叠 / 展开第 `hunk` 处红绿差异块。
fn toggle_diff_hunk(this: &mut Browser, hunk: usize, cx: &mut Context<Browser>) {
    let Some(p) = &mut this.preview else { return };
    if !p.diff_folded.remove(&hunk) {
        p.diff_folded.insert(hunk);
    }
    p.diff_rev = p.diff_rev.wrapping_add(1);
    *p.diff_cache.borrow_mut() = None;
    p.hits_key = None;
    p.sel = None;
    find(this, 0, cx);
}

/// 切换 update 差异红绿块的显示 / 隐藏（记忆在全局设置中）。
fn set_diff_on(this: &mut Browser, on: bool, cx: &mut Context<Browser>) {
    this.settings.show_update_diff = on;
    this.save_settings();
    if let Some(p) = &mut this.preview {
        p.diff_on = on && p.content.diff.as_ref().is_some_and(|d| !d.is_empty());
        if p.diff_on {
            p.json_on = false;
        }
        p.sel = None;
        p.hits_key = None;
        p.scroll = UniformListScrollHandle::new();
    }
    find(this, 0, cx);
}

/// 跳转到上一处 / 下一处差异块（若目标块处于折叠态则自动展开并居中滚动）。
fn jump_diff_hunk(this: &mut Browser, step: isize) {
    let fallback_w = f32::from(this.preview_bounds.get().size.width);
    let Some(p) = &mut this.preview else { return };
    let total = p.content.diff.as_ref().map_or(0, |d| d.hunks.len());
    if total == 0 {
        return;
    }
    let next = usize::try_from((isize::try_from(p.diff_hunk).unwrap_or(0) + step).rem_euclid(isize::try_from(total).unwrap_or(1))).unwrap_or(0);
    p.diff_hunk = next;
    if p.diff_folded.remove(&next) {
        p.diff_rev = p.diff_rev.wrapping_add(1);
        *p.diff_cache.borrow_mut() = None;
        p.hits_key = None;
    }
    if let Some(dv) = diff_view_of(p)
        && let Some(&row) = dv.hunk_rows.get(next)
    {
        let vrow = visual_row_of(p, Mode::Read, true, fallback_w, row);
        p.scroll.scroll_to_item(vrow, ScrollStrategy::Center);
    }
}

/// 折叠 / 展开从第 `line` 行开头的块（阅读视图的结构化文本）。选择按显示的行记，折叠后不一致了，清掉。
fn toggle_fold(this: &mut Browser, line: usize) {
    let Some(p) = &mut this.preview else { return };
    if !p.folded.remove(&line) {
        p.folded.insert(line);
    }
    p.folded_rev = p.folded_rev.wrapping_add(1);
    p.sel = None;
}

/// 表格 / 结构双击跳进编辑页时，仅同步搜索高亮而不劫持光标位置。
fn sync_edit_hits(this: &mut Browser, jumped_line: usize, cx: &mut Context<Browser>) {
    let needle = this.search_text.to_lowercase();
    let Some(p) = &mut this.preview else { return };
    if needle.is_empty() {
        let had = !p.hits.is_empty();
        p.hits.clear();
        p.hits_key = None;
        if had {
            p.hits_rev = p.hits_rev.wrapping_add(1);
        }
        if let Some(ed) = p.editor.clone() {
            ed.update(cx, |e, cx| e.set_hits(Vec::new(), None, cx));
        }
        return;
    }
    let Some(ed) = p.editor.clone() else { return };
    let key = (needle.clone(), Mode::Edit, p.lines_rev, p.json_on, p.diff_on, p.diff_rev);
    if p.hits_key.as_ref() != Some(&key) {
        p.hits = {
            let r = ed.read(cx);
            r.doc().lines().iter().enumerate().filter_map(|(i, t)| t.to_lowercase().contains(&needle).then_some(i)).collect()
        };
        p.hits_key = Some(key);
        p.hits_rev = p.hits_rev.wrapping_add(1);
    }
    let cur = if let Ok(idx) = p.hits.binary_search(&jumped_line) {
        p.hit = idx;
        Some(jumped_line)
    } else {
        p.hit = p.hit.min(p.hits.len().saturating_sub(1));
        p.hits.get(p.hit).copied()
    };
    let hits_copy = p.hits.clone();
    ed.update(cx, |e, cx| e.set_hits(hits_copy, cur, cx));
}

/// 仅在搜索词 / 模式 / 内容变化时重建命中表，翻页步进（`step != 0`）直接复用命中表不重扫全文。
pub fn find(this: &mut Browser, step: isize, cx: &mut Context<Browser>) {
    let needle = this.search_text.to_lowercase();
    let mode = this.mode;
    let fallback_w = f32::from(this.preview_bounds.get().size.width);
    let Some(p) = &mut this.preview else { return };
    if needle.is_empty() {
        let had = !p.hits.is_empty();
        p.hits.clear();
        p.hits_key = None;
        if had {
            p.hits_rev = p.hits_rev.wrapping_add(1);
        }
        if let Some(ed) = p.editor.clone() {
            ed.update(cx, |e, cx| e.set_hits(Vec::new(), None, cx));
        }
        return;
    }
    if mode == Mode::Edit
        && let Some(ed) = p.editor.clone()
    {
        let key = (needle.clone(), mode, p.lines_rev, p.json_on, p.diff_on, p.diff_rev);
        let rebuilt = p.hits_key.as_ref() != Some(&key);
        if rebuilt {
            p.hits = {
                let r = ed.read(cx);
                r.doc().lines().iter().enumerate().filter_map(|(i, t)| t.to_lowercase().contains(&needle).then_some(i)).collect()
            };
            p.hits_key = Some(key);
            p.hits_rev = p.hits_rev.wrapping_add(1);
            p.hit = 0;
        }
        let n = p.hits.len();
        if n == 0 {
            ed.update(cx, |e, cx| e.set_hits(Vec::new(), None, cx));
            return;
        }
        if step != 0 {
            p.hit = usize::try_from((isize::try_from(p.hit).unwrap_or(0) + step).rem_euclid(isize::try_from(n).unwrap_or(1))).unwrap_or(0);
        } else if !rebuilt {
            p.hit = p.hit.min(n - 1);
        }
        let Some(&target) = p.hits.get(p.hit) else { return };
        let span = {
            let r = ed.read(cx);
            let t = r.doc().line(target);
            let low = t.to_lowercase();
            low.find(&needle).map(|i| if low.len() == t.len() { (i, i + needle.len()) } else { (0, t.len()) })
        };
        let hits_copy = p.hits.clone();
        ed.update(cx, |e, cx| {
            e.set_hits(hits_copy, Some(target), cx);
            if let Some((s, end)) = span {
                e.select_match(target, s, end, cx);
            } else {
                e.jump_to_line(target, cx);
            }
        });
        return;
    }
    let key = (needle.clone(), mode, p.lines_rev, p.json_on, p.diff_on, p.diff_rev);
    let rebuilt = p.hits_key.as_ref() != Some(&key);
    if rebuilt {
        p.hits = match (tree_of(&p.content), mode) {
            (Some(t), Mode::Tree) => (0..t.nodes.len()).filter(|&i| t.node_text(i).to_lowercase().contains(&needle)).collect(),
            _ => {
                let rows = Rows::new(p, mode);
                match &rows.kind {
                    // 文本：按行号记（折叠着的块里的也算），跳过去时展开。
                    Kind::Lines(l) => (0..l.len()).filter(|&i| l.get(i).is_some_and(|t| t.to_lowercase().contains(&needle))).collect(),
                    _ => (0..rows.len()).filter(|&r| rows.cells(r).iter().any(|c| c.to_lowercase().contains(&needle))).collect(),
                }
            }
        };
        p.hits_key = Some(key);
        p.hits_rev = p.hits_rev.wrapping_add(1);
        p.hit = 0;
    }
    let n = p.hits.len();
    if n == 0 {
        return;
    }
    if step != 0 {
        p.hit = usize::try_from((isize::try_from(p.hit).unwrap_or(0) + step).rem_euclid(isize::try_from(n).unwrap_or(1))).unwrap_or(0);
    } else if !rebuilt {
        p.hit = p.hit.min(n - 1);
    }
    let Some(&target) = p.hits.get(p.hit) else { return };
    // 树状视图：展开全部祖先节点以露出命中行。
    let row = match (tree_of(&p.content), mode) {
        (Some(t), Mode::Tree) => {
            let t: Arc<Tree> = t.clone();
            let before = p.tree_open.len();
            for (j, nd) in t.nodes.iter().enumerate().take(target) {
                if nd.end > target {
                    p.tree_open.insert(j);
                }
            }
            if p.tree_open.len() != before {
                p.tree_open_rev = p.tree_open_rev.wrapping_add(1);
            }
            match tree_visible_of(p, &t).iter().position(|&i| i == target) {
                Some(r) => r,
                None => return,
            }
        }
        _ => {
            let st = Rows::new(p, mode).st;
            if let Some(st) = st {
                let before = p.folded.len();
                st.reveal(&mut p.folded, target);
                if p.folded.len() != before {
                    p.folded_rev = p.folded_rev.wrapping_add(1);
                }
            }
            Rows::new(p, mode).row_of_line(target).unwrap_or(target)
        }
    };
    let (at, vrow) = {
        let rows = Rows::new(p, mode);
        let cells = rows.cells(row);
        let at = cells.iter().enumerate().find_map(|(c, t)| {
            let low = t.to_lowercase();
            let i = low.find(&needle)?;
            Some(if low.len() == t.len() { (c, i, i + needle.len()) } else { (c, 0, t.len()) })
        });
        let vrow = match visual_map_of(p, mode, &rows, true, fallback_w) {
            Some(vm) => vm.first_vis(row),
            None => row,
        };
        (at, vrow)
    };
    if let Some((c, s, e)) = at {
        p.sel = Some(Sel { anchor: Pos { row, cell: c, idx: s }, head: Pos { row, cell: c, idx: e } });
    }
    p.scroll.scroll_to_item(vrow, ScrollStrategy::Center);
}

/// 折叠态安全定位到第 `line` 行：先展开包含它的折叠块，再换算为可见行号。
pub fn locate_line(p: &mut Preview, mode: Mode, line: usize) -> usize {
    if mode == Mode::Read
        && p.diff_on
        && !p.json_on
        && let Some(diff) = p.content.diff.as_deref()
        && !diff.is_empty()
    {
        // 若目标行落在某个已折叠的差异块内，先展开该差异块再查行号。
        if let Some(hi) = diff.hunks.iter().position(|h| line >= h.new_start && line < h.new_start + h.new_len.max(1))
            && p.diff_folded.remove(&hi)
        {
            p.diff_rev = p.diff_rev.wrapping_add(1);
            *p.diff_cache.borrow_mut() = None;
            p.hits_key = None;
        }
        if let Some(dv) = diff_view_of(p)
            && let Some(r) = dv.rows.iter().position(|row| match row.kind {
                DiffRowKind::Same { new_no } | DiffRowKind::Added { new_no, .. } => new_no == line,
                DiffRowKind::Folded { new_start, .. } => new_start == line,
                DiffRowKind::Removed { .. } => false,
            })
        {
            return r;
        }
    }
    let st = Rows::new(p, mode).st;
    if let Some(st) = st {
        let before = p.folded.len();
        st.reveal(&mut p.folded, line);
        if p.folded.len() != before {
            p.folded_rev = p.folded_rev.wrapping_add(1);
        }
    }
    Rows::new(p, mode).row_of_line(line).unwrap_or(line)
}

// ---------------------------------------------------------------------- 编辑模式（CodeEditor）

/// 为当前可编辑预览惰性创建并订阅多行 [`CodeEditor`] 实体。
pub fn ensure_editor(this: &mut Browser, cx: &mut Context<Browser>) -> Option<Entity<CodeEditor>> {
    if let Some(ed) = this.preview.as_ref().and_then(|p| p.editor.clone()) {
        return Some(ed);
    }
    let (lines, base, origin, initial_structure, syntax_lang) = {
        let p = this.preview.as_ref()?;
        if p.content.edit.is_none() || p.edit_error.is_some() {
            return None;
        }
        // 编辑未改动原文时直接复用阅读模式已缓存的结构信息（零重复解析），否则分析一次。
        let st = if !p.dirty
            && matches!(p.source, Source::Original)
            && let Body::Text { lines: orig, .. } = &p.content.body
        {
            structure_of(p, Mode::Read, orig)
        } else {
            structure_of(p, Mode::Edit, &p.lines)
        };
        let hint = match &p.content.body {
            Body::Text { syntax, .. } => *syntax,
            _ => vnab_core::browse::TextSyntax::Auto,
        };
        let lang = super::syntax::SyntaxLang::resolve(hint, &p.content.name, &p.lines, false);
        (p.lines.clone(), p.base.clone(), p.origin.clone(), st, lang)
    };
    let fallback_w = f32::from(this.preview_bounds.get().size.width);
    let ed = cx.new(|cx| CodeEditor::new(lines, base, origin, initial_structure, syntax_lang, true, fallback_w, cx));
    let sub = cx.subscribe(&ed, |this, ed, ev: &EditorEvent, cx| match ev {
        EditorEvent::Changed => {
            let (dirty, changed) = {
                let r = ed.read(cx);
                (r.is_dirty(), r.changed_count())
            };
            if let Some(p) = &mut this.preview {
                p.dirty = dirty;
                p.changed_lines = changed;
                p.bump_lines_rev();
            }
            cx.notify();
        }
        EditorEvent::Interacted => {
            this.copy_target = crate::app::CopyTarget::Preview;
            if let Some(p) = &this.preview {
                p.props.clear_selection();
            }
            if this.has_popups() {
                this.close_all_popups();
                cx.notify();
            }
        }
        EditorEvent::ContextMenu(pos) => {
            this.copy_target = crate::app::CopyTarget::Preview;
            let caps = {
                let r = ed.read(cx);
                crate::menu::EditorMenuCaps { has_selection: r.doc().has_selection(), can_undo: r.can_undo(), can_redo: r.can_redo() }
            };
            let Some(p) = &this.preview else { return };
            let pctx = super::menu_ctx(p);
            let model = crate::menu::registry::build_preview_editor_menu(&pctx, caps);
            this.open_context_menu("preview-editor-menu", crate::menu::MenuAnchor::Cursor(*pos), model, cx);
        }
    });
    let obs = cx.observe(&ed, |_, _, cx| cx.notify());
    if let Some(p) = &mut this.preview {
        p.editor = Some(ed.clone());
        p.editor_sub = vec![sub, obs];
    }
    Some(ed)
}

/// 保存或回封前将 [`CodeEditor`] 中的最新文本行与 `origin` 同步回 `Preview`。
pub fn sync_editor_to_preview(p: &mut Preview, cx: &App) {
    if let Some(ed) = &p.editor {
        let r = ed.read(cx);
        let (lines, origin) = r.export_lines_and_origin();
        p.lines = lines;
        p.origin = origin;
        p.dirty = r.is_dirty();
        p.changed_lines = r.changed_count();
    }
}

/// 保存已编辑文本（`rebuild == true` 时同时经引擎执行回封）。
///
/// 回封模式下不提前覆盖 `&edit.saved`：各引擎的 `Game::rebuild` 先校验后原子写盘，
/// `Preview` 的已保存状态仅在后台回封任务无错完成后才更新。
pub fn save_edit(this: &mut Browser, rebuild: bool, cx: &mut Context<Browser>) {
    let Some(p) = &mut this.preview else { return };
    sync_editor_to_preview(p, cx);
    let Some(edit) = p.content.edit.clone() else { return };
    let text = match saved_text(p) {
        Ok(t) => t,
        Err(e) => {
            this.put(Line::error(Cat::Save, format!("{e:#}")));
            return;
        }
    };
    if rebuild || edit.is_embedded() {
        let key = p.content.key.clone();
        let lines_rev = p.lines_rev;
        let Some(game) = p.game.clone() else { return };
        this.spawn_rebuild_task(key, lines_rev, edit, text, game, true, cx);
        return;
    }
    match vnab_core::fsx::write(&edit.saved, text.as_bytes()) {
        Ok(()) => {
            mark_saved(p, &edit.saved, &text, cx);
            let msg = this.to_line(Line::ok(Cat::Save, ""), &edit.saved);
            this.put(msg);
        }
        Err(e) => {
            this.put(Line::error(Cat::Save, format!("{e:#}")));
        }
    }
}

/// 从 `embedded:<exe_rel>|<file>` 还原原始宿主 PE 的磁盘路径（位于游戏根目录或子目录）。
fn embedded_origin_pe(edit: &vnab_core::browse::Edit, game: &dyn vnab_core::engine::Game) -> Option<std::path::PathBuf> {
    let rest = edit.kind.strip_prefix(vnab_core::browse::EDIT_KIND_EMBEDDED_PREFIX)?;
    let (exe_rel, _) = rest.split_once('|')?;
    Some(game.root().join(exe_rel))
}

/// 将编辑后的 PE 内嵌文件回写输出到用户选择的路径（默认当前 PE 所在根目录，默认文件名 `<原名>.crack.<ext>`）。
pub fn save_embedded_as(this: &mut Browser, cx: &mut Context<Browser>) {
    let Some(p) = &mut this.preview else { return };
    sync_editor_to_preview(p, cx);
    let Some(edit) = p.content.edit.clone().filter(vnab_core::browse::Edit::is_embedded) else { return };
    let Some(game) = p.game.clone() else { return };
    let text = match saved_text(p) {
        Ok(t) => t,
        Err(e) => {
            this.put(Line::error(Cat::Save, format!("{e:#}")));
            return;
        }
    };
    let key = p.content.key.clone();
    let lines_rev = p.lines_rev;
    let orig_pe = embedded_origin_pe(&edit, game.as_ref()).unwrap_or_else(|| game.root().join(edit.saved.file_name().unwrap_or_default()));
    let default_dir = orig_pe.parent().map_or_else(|| game.root().to_path_buf(), Path::to_path_buf);
    let default_name = vnab_core::pe_audit::default_crack_name(&orig_pe);
    let work_out = edit.saved.clone();
    let sibling_crack = vnab_core::unpack::default_output_path(&orig_pe);

    let rx = cx.prompt_for_new_path(&crate::app::existing_dir(&default_dir), Some(&default_name));
    cx.spawn(async move |weak, cx| {
        if let Ok(Ok(Some(dest))) = rx.await {
            let _ = weak.update(cx, |this, cx| {
                if vnab_core::pe_audit::is_same_file_path(&dest, &orig_pe) {
                    this.settings.console = true;
                    this.put(Line::error(
                        Cat::Save,
                        tr!(
                            "拒绝覆盖原游戏可执行文件，请选择工作目录或其他文件名（如 xxx.crack.exe）",
                            "Refusing to overwrite original executable; choose work folder or another filename (e.g. xxx.crack.exe)"
                        ),
                    ));
                    cx.notify();
                    return;
                }
                let mut custom_edit = edit.clone();
                custom_edit.saved = dest.clone();
                let refresh_preview = vnab_core::pe_audit::is_same_file_path(&dest, &work_out) || vnab_core::pe_audit::is_same_file_path(&dest, &sibling_crack);
                this.spawn_rebuild_task(key, lines_rev, custom_edit, text, game, refresh_preview, cx);
            });
        }
    })
    .detach();
}

// ---------------------------------------------------------------------- 十六进制字节编辑

/// Hex 自由编辑模式的状态（支持逐行编辑十六进制字节、追加字节与直接写回）。
pub struct HexEditState {
    pub bytes: Vec<u8>,
    /// 当前打开的行内编辑框：`(行号, 输入框, 当前草稿)`。
    pub row_edit: Option<(usize, Entity<TextInput>, String)>,
    pub error: Option<String>,
    /// 缓存脏标志（仅在提交/还原时更新，避免每帧比较数千万字节）。
    pub dirty: bool,
    /// 单调递增修订号（供滚动条刻度缓存失效）。
    pub rev: u64,
}

/// 解析十六进制字节字符串（忽略空白与换行，校验所有字符为合法十六进制且位数为偶数）。
pub fn parse_hex_bytes(input: &str) -> anyhow::Result<Vec<u8>> {
    let mut digits = Vec::with_capacity(input.len());
    for (idx, ch) in input.chars().enumerate() {
        if ch.is_ascii_whitespace() {
            continue;
        }
        let Some(nibble) = ch.to_digit(16) else {
            let pos = idx + 1;
            anyhow::bail!("{}", trf!("第 {pos} 个字符 '{ch}' 不是有效的十六进制数字", "Character '{ch}' at position {pos} is not a valid hex digit"));
        };
        digits.push(nibble as u8);
    }
    anyhow::ensure!(
        digits.len().is_multiple_of(2),
        "{}",
        trf!("十六进制字符数为奇数（{} 位），请补全最后一个字节", "Odd number of hex digits ({}); complete the last byte", digits.len())
    );
    let mut out = Vec::with_capacity(digits.len() / 2);
    for &[hi, lo] in digits.as_chunks::<2>().0 {
        let pair = [hi, lo];
        out.push((pair[0] << 4) | pair[1]);
    }
    Ok(out)
}

/// 将字节切片格式化为空格分隔的大写十六进制字符串。
#[must_use]
pub fn format_hex_bytes(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len().saturating_mul(3));
    for (i, b) in bytes.iter().enumerate() {
        if i > 0 {
            out.push(' ');
        }
        let _ = std::fmt::Write::write_fmt(&mut out, format_args!("{b:02X}"));
    }
    out
}

/// 在 `Preview::new` 中一次性计算是否允许 Hex 直接改字节（避免每帧在 UI 线程调用 `fsx::check_writable`）。
#[must_use]
pub fn compute_can_edit_hex(
    game: Option<&Arc<dyn vnab_core::engine::Game>>, import_actions: &[vnab_core::browse::ImportAction], loc: &vnab_core::browse::Loc, content_name: &str,
    is_pe: bool,
) -> bool {
    if game.is_some() && import_actions.iter().any(|a| a.id == vnab_core::browse::action_id::REPLACE_RAW) {
        return true;
    }
    if let Some(path) = super::pe::disk_path(loc, game, content_name) {
        // 游戏目录内的 PE 虽然原文件只读，但 Hex 保存一律走工作目录或“另存为 PE…”并过自动审查，不应误隐藏编辑入口。
        return is_pe || (matches!(loc, vnab_core::browse::Loc::Path(_)) && vnab_core::fsx::check_writable(&path).is_ok());
    }
    false
}

fn hex_row_modified(orig: &[u8], cur: &[u8], row: usize) -> bool {
    let start = row * 16;
    let a = orig.get(start..(start + 16).min(orig.len())).unwrap_or_default();
    let b = cur.get(start..(start + 16).min(cur.len())).unwrap_or_default();
    a != b
}

/// 将当前行内 Hex 输入提交回 `HexEditState::bytes`；格式无效时记录错误并返回 `false`。
fn commit_hex_pending(this: &mut Browser) -> bool {
    let Some(p) = &mut this.preview else { return true };
    let orig = p.content.bytes.clone();
    let Some(he) = &mut p.hex_edit else { return true };
    let Some((row, _, draft)) = he.row_edit.take() else { return true };
    match parse_hex_bytes(&draft) {
        Ok(parsed) => {
            let start = row * 16;
            if start <= he.bytes.len() {
                let end = (start + 16).min(he.bytes.len());
                he.bytes.splice(start..end, parsed);
            } else {
                he.bytes.extend_from_slice(&parsed);
            }
            he.dirty = he.bytes != *orig;
            he.rev = he.rev.wrapping_add(1);
            he.error = None;
            true
        }
        Err(e) => {
            he.error = Some(format!("{e:#}"));
            false
        }
    }
}

/// Hex 行内编辑器按 ↑ / ↓：提交当前行并跳至上一行 / 下一行。
pub fn step_hex_edit(this: &mut Browser, delta: isize, window: &mut Window, cx: &mut Context<Browser>) {
    let Some(row) = this.preview.as_ref().and_then(|p| p.hex_edit.as_ref()).and_then(|h| h.row_edit.as_ref()).map(|(r, _, _)| *r) else {
        return;
    };
    if !commit_hex_pending(this) {
        cx.notify();
        return;
    }
    let rows = this.preview.as_ref().and_then(|p| p.hex_edit.as_ref()).map_or(0, |h| h.bytes.len().div_ceil(16).max(1));
    let next = usize::try_from((isize::try_from(row).unwrap_or(0) + delta).clamp(0, isize::try_from(rows).unwrap_or(1) - 1)).unwrap_or(0);
    if next != row {
        start_hex_row_edit(this, next, window, cx);
        cx.notify();
    }
}

fn start_hex_row_edit(this: &mut Browser, row: usize, window: &mut Window, cx: &mut Context<Browser>) {
    if !commit_hex_pending(this) {
        cx.notify();
        return;
    }
    let Some(p) = &mut this.preview else { return };
    let Some(he) = &mut p.hex_edit else { return };
    let start = row * 16;
    let slice = he.bytes.get(start..(start + 16).min(he.bytes.len())).unwrap_or_default();
    let initial = format_hex_bytes(slice);
    p.sel = Some(Sel::at(Pos { row, cell: 0, idx: 0 }));
    p.scroll.scroll_to_item(row, ScrollStrategy::Top);
    let input = cx.new(|cx| {
        let mut t = TextInput::new(tr!("输入十六进制字节，如 48 65 6C 6C 6F", "Type hex bytes, e.g. 48 65 6C 6C 6F"), cx).monospace().compact();
        t.set_text(initial.clone(), cx);
        t
    });
    let sub = cx.subscribe_in(&input, window, move |this, inp, ev: &InputEvent, window, cx| {
        match ev {
            InputEvent::Changed(t) => {
                if let Some(he) = this.preview.as_mut().and_then(|p| p.hex_edit.as_mut()) {
                    if let Some((_, _, draft)) = &mut he.row_edit {
                        draft.clone_from(t);
                    }
                    he.error = parse_hex_bytes(t).err().map(|e| format!("{e:#}"));
                }
            }
            InputEvent::Submitted(t) => {
                if let Some(he) = this.preview.as_mut().and_then(|p| p.hex_edit.as_mut())
                    && let Some((_, _, draft)) = &mut he.row_edit
                {
                    draft.clone_from(t);
                }
                if commit_hex_pending(this) {
                    let next = row + 1;
                    let total = this.preview.as_ref().and_then(|p| p.hex_edit.as_ref()).map_or(0, |h| h.bytes.len().div_ceil(16));
                    if next < total {
                        start_hex_row_edit(this, next, window, cx);
                    } else if let Some(p) = &this.preview {
                        window.focus(&p.focus);
                    }
                }
            }
            InputEvent::Dismissed => {
                if let Some(he) = this.preview.as_mut().and_then(|p| p.hex_edit.as_mut()) {
                    he.row_edit = None;
                    he.error = None;
                }
                if let Some(p) = &this.preview {
                    window.focus(&p.focus);
                }
            }
            InputEvent::ContextMenu(pos) => {
                this.open_text_input_menu(inp.clone(), *pos, cx);
                return;
            }
        }
        cx.notify();
    });
    sub.detach();
    window.focus(&input.read(cx).focus_handle(cx));
    if let Some(he) = this.preview.as_mut().and_then(|p| p.hex_edit.as_mut()) {
        he.error = None;
        he.row_edit = Some((row, input, initial));
    }
}

/// 判断当前预览是否为磁盘上的 PE 可执行文件 / DLL（严格依据 PE 静态分析结果或 `MZ`+`PE\0\0` 魔数，不看扩展名）。
fn pe_hex_path(p: &Preview) -> Option<std::path::PathBuf> {
    let path = super::pe::disk_path(&p.loc, p.game.as_ref(), &p.content.name)?;
    if p.pe.is_some() || vnab_core::unpack::pe_inspect::looks_like_pe(&p.content.bytes) {
        return Some(path);
    }
    None
}

/// 将 Hex 编辑后的 PE 字节保存到工作目录（`to_work == true`）或弹出“另存为 PE…”选择输出目录（默认当前根目录 `<原名>.crack.<ext>`）。
fn save_pe_hex(this: &mut Browser, to_work: bool, cx: &mut Context<Browser>) {
    if !commit_hex_pending(this) {
        cx.notify();
        return;
    }
    let Some(p) = &this.preview else { return };
    let Some(he) = &p.hex_edit else { return };
    let Some(orig_path) = pe_hex_path(p) else { return };
    // 大型 PE 预览只截取前 64 KiB：读取磁盘完整原 PE 并将编辑过的前缀拼回，避免误截断 PE 其余节与附加区。
    let full_orig = match std::fs::read(&orig_path) {
        Ok(b) => b,
        Err(e) => {
            this.put(Line::error(Cat::Save, trf!("读取原可执行文件失败：{e}", "Failed to read original executable: {e}")));
            return;
        }
    };
    let preview_len = p.content.bytes.len();
    let new_bytes = if preview_len < full_orig.len() {
        let mut merged = Vec::with_capacity(he.bytes.len() + full_orig.len().saturating_sub(preview_len));
        merged.extend_from_slice(&he.bytes);
        if let Some(tail) = full_orig.get(preview_len..) {
            merged.extend_from_slice(tail);
        }
        merged
    } else {
        he.bytes.clone()
    };
    let base_bytes = full_orig;
    let bases: Vec<std::path::PathBuf> = match &p.game {
        Some(g) => vec![g.work(), g.root().to_path_buf()],
        None => orig_path.parent().map(|d| vec![d.to_path_buf()]).unwrap_or_default(),
    };
    let base_label = tr!("原 PE 文件（Hex 字节编辑）", "Original PE (Hex byte edit)").to_owned();
    if to_work {
        let Some(game) = &p.game else { return };
        let rel = orig_path.strip_prefix(game.root()).unwrap_or_else(|_| Path::new(orig_path.file_name().unwrap_or_default()));
        let dest = vnab_core::workplace::ARCHIVE_OUT.under(&game.work()).join(rel);
        this.save_pe_bytes_audited(orig_path, dest, base_bytes, new_bytes, base_label, bases, cx);
        return;
    }
    let default_dir = orig_path.parent().map_or_else(std::env::temp_dir, Path::to_path_buf);
    let default_name = vnab_core::pe_audit::default_crack_name(&orig_path);
    let rx = cx.prompt_for_new_path(&crate::app::existing_dir(&default_dir), Some(&default_name));
    cx.spawn(async move |weak, cx| {
        if let Ok(Ok(Some(dest))) = rx.await {
            let _ = weak.update(cx, |this, cx| {
                this.save_pe_bytes_audited(orig_path, dest, base_bytes, new_bytes, base_label, bases, cx);
            });
        }
    })
    .detach();
}

/// 将 Hex 编辑后的字节写回引擎（`replace_raw`）或可写散文件；PE 文件一律经自动审查输出到工作目录或另存为新路径（绝不就地覆盖原 PE）。
pub fn save_hex_edit(this: &mut Browser, cx: &mut Context<Browser>) {
    if !commit_hex_pending(this) {
        cx.notify();
        return;
    }
    let Some(p) = &this.preview else { return };
    if pe_hex_path(p).is_some() {
        let has_game = p.game.is_some();
        save_pe_hex(this, has_game, cx);
        return;
    }
    let Some(he) = &p.hex_edit else { return };
    let new_bytes = he.bytes.clone();
    let loc = p.loc.clone();
    let name = p.content.name.clone();
    if let Some(game) = p.game.clone().filter(|_| p.import_actions.iter().any(|a| a.id == vnab_core::browse::action_id::REPLACE_RAW)) {
        let title = trf!("写回字节 {}", "Write bytes {}", name);
        this.exec_write_item(game, loc, vnab_core::browse::action_id::REPLACE_RAW, title, new_bytes, cx);
        return;
    }
    if let vnab_core::browse::Loc::Path(path) = loc {
        match vnab_core::fsx::write(&path, &new_bytes) {
            Ok(()) => {
                let msg = this.to_line(Line::ok(Cat::Save, vnab_core::log::size(new_bytes.len() as u64)), &path);
                this.put(msg);
                this.clear_cache();
                if this.active > 0 && this.active < this.columns.len() {
                    this.pending_preview_reload = true;
                    this.refresh_listings();
                } else {
                    this.refresh_listings();
                    this.reload_preview(cx);
                }
            }
            Err(e) => {
                this.put(Line::error(Cat::Save, format!("{e:#}")));
            }
        }
    }
}

fn hex_bar(this: &Browser, cx: &mut Context<Browser>) -> Option<Div> {
    let p = this.preview.as_ref()?;
    if !p.can_edit_hex {
        return None;
    }
    let editing = p.hex_edit.is_some();
    let mut bar = div().flex().items_center().gap_2().px(px(10.)).py(px(4.)).flex_wrap().border_b_1().border_color(rgb(border())).child(
        chip("hex-edit-toggle", tr!("编辑字节", "Edit bytes"), editing)
            .tooltip(tip(tr!("开启 / 关闭十六进制字节直接编辑", "Toggle direct hex byte editing")))
            .on_click(cx.listener(|this, _, _, cx| {
                if let Some(p) = &mut this.preview {
                    if p.hex_edit.is_some() {
                        p.hex_edit = None;
                    } else {
                        p.hex_edit = Some(HexEditState { bytes: p.content.bytes.as_ref().clone(), row_edit: None, error: None, dirty: false, rev: 0 });
                    }
                }
                cx.notify();
            })),
    );
    if let Some(he) = &p.hex_edit {
        let orig_len = p.content.bytes.len();
        let cur_len = he.bytes.len();
        let dirty = he.dirty || he.row_edit.is_some();
        let valid = he.error.is_none();
        let size_note = if cur_len == orig_len {
            vnab_core::log::items(cur_len, "字节", "bytes")
        } else {
            format!("{orig_len} → {}", vnab_core::log::items(cur_len, "字节", "bytes"))
        };
        bar = bar
            .child(button("hex-append", tr!("+ 追加字节", "+ Append bytes"), false, true).on_click(cx.listener(|this, _, window, cx| {
                let row = this.preview.as_ref().and_then(|p| p.hex_edit.as_ref()).map_or(0, |h| h.bytes.len() / 16);
                start_hex_row_edit(this, row, window, cx);
                cx.notify();
            })))
            .child(button("hex-reset", tr!("还原", "Reset"), false, dirty || he.error.is_some()).on_click(cx.listener(|this, _, _, cx| {
                if let Some(p) = &mut this.preview {
                    let orig = p.content.bytes.as_ref().clone();
                    let next_rev = p.hex_edit.as_ref().map_or(1, |h| h.rev.wrapping_add(1));
                    p.hex_edit = Some(HexEditState { bytes: orig, row_edit: None, error: None, dirty: false, rev: next_rev });
                }
                cx.notify();
            })))
            .when_else(
                pe_hex_path(p).is_some(),
                |bar| {
                    let pe_p = pe_hex_path(p);
                    let crack_name = pe_p.as_deref().map_or_else(|| "out.crack.exe".to_owned(), vnab_core::pe_audit::default_crack_name);
                    let in_game = p.game.is_some();
                    bar.when(in_game, |b| {
                        b.child(
                            button("hex-save-work", tr!("保存到工作目录", "Save to Work Folder"), true, dirty && valid)
                                .tooltip(tip(tr!(
                                    "经 PE 自动审查后输出到 workplace/archive/out/（不覆盖原文件）",
                                    "Audit and save patched PE to workplace/archive/out/ (never overwrites original)"
                                )))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    save_pe_hex(this, true, cx);
                                    cx.notify();
                                })),
                        )
                    })
                    .child(
                        button("hex-save-as", tr!("另存为 PE…", "Save PE As…"), !in_game, dirty && valid)
                            .tooltip(tip(trf!(
                                "选择输出目录保存修改后的 PE（默认当前根目录 {crack_name}，保存前自动审查）",
                                "Choose folder to save patched PE (defaults to {crack_name}; auto-audited before write)"
                            )))
                            .on_click(cx.listener(|this, _, _, cx| {
                                save_pe_hex(this, false, cx);
                                cx.notify();
                            })),
                    )
                },
                |bar| {
                    bar.child(button("hex-save", tr!("保存写回", "Save bytes"), true, dirty && valid).on_click(cx.listener(|this, _, _, cx| {
                        save_hex_edit(this, cx);
                        cx.notify();
                    })))
                },
            )
            .child(
                div()
                    .text_size(px(11.5))
                    .text_color(rgb(if dirty { warning() } else { secondary() }))
                    .child(format!("{}{size_note}", if dirty { tr!("● 已修改 · ", "● modified · ") } else { "" })),
            );
        if let Some(err) = &he.error {
            return Some(
                div().flex().flex_col().child(bar).child(
                    div()
                        .mx(px(10.))
                        .my(px(3.))
                        .px(px(8.))
                        .py(px(3.))
                        .rounded(px(5.))
                        .bg(rgba(hover()))
                        .text_size(px(11.5))
                        .text_color(rgb(danger()))
                        .child(err.clone()),
                ),
            );
        }
    }
    Some(bar)
}

fn discard(this: &mut Browser, cx: &mut Context<Browser>) {
    let Some(p) = &mut this.preview else { return };
    p.lines = p.base.clone();
    p.origin = (0..p.lines.len()).map(Some).collect();
    p.dirty = false;
    p.changed_lines = 0;
    if let Some(ed) = p.editor.clone() {
        ed.update(cx, |e, cx| e.reset_to_base(cx));
    }
    p.bump_lines_rev();
}

fn source_name(s: &Source) -> &'static str {
    match s {
        Source::WorkCopy(_) => tr!("工作区副本", "Work copy"),
        Source::Original => tr!("原文件", "Original"),
        Source::InPlace => tr!("这个文件", "This file"),
    }
}

fn edit_bar(this: &Browser, cx: &mut Context<Browser>) -> Option<Div> {
    let p = this.preview.as_ref()?;
    let edit = p.content.edit.as_ref()?;
    let (can_undo, can_redo, cur_line, cur_col, sel_chars, n, on_protected) = match &p.editor {
        Some(ed) => {
            let r = ed.read(cx);
            let (l, c) = r.cursor_line_col();
            (r.can_undo(), r.can_redo(), l, c, r.selected_char_count(), r.changed_count(), r.is_caret_on_protected())
        }
        None => (false, false, 1, 1, 0, p.changed_lines, false),
    };
    let embedded = edit.is_embedded();
    let target = trf!("保存到 {}", "Saves to {}", edit.saved.display());
    let banner = if embedded {
        match &p.source {
            Source::WorkCopy(path) => trf!("保存将更新修改版可执行文件 {}", "Saving updates the patched executable {}", path.display()),
            _ => trf!("保存将输出修改版可执行文件到 {}", "Saving outputs the patched executable to {}", edit.saved.display()),
        }
    } else {
        match &p.source {
            Source::WorkCopy(path) => {
                trf!("载入的是工作区里改过的副本 {}（保存覆盖它）", "Loaded the edited work copy {} (saving overwrites it)", path.display())
            }
            Source::Original => trf!("载入的是原文件；保存写到 {}", "Loaded the original; saving writes {}", edit.saved.display()),
            Source::InPlace => trf!("直接修改这个文件：{}", "Editing this file in place: {}", edit.saved.display()),
        }
    };
    let cursor_status = if sel_chars > 0 {
        trf!("行 {cur_line}, 列 {cur_col} · 已选 {sel_chars} 字符", "Ln {cur_line}, Col {cur_col} · {sel_chars} selected")
    } else {
        trf!("行 {cur_line}, 列 {cur_col}", "Ln {cur_line}, Col {cur_col}")
    };
    let bar = div()
        .flex()
        .items_center()
        .gap_2()
        .px(px(10.))
        .py(px(4.))
        .flex_wrap()
        .child(button("e-undo", tr!("撤销", "Undo"), false, can_undo).tooltip(tip(tr!("撤销（Ctrl+Z）", "Undo (Ctrl+Z)"))).on_click(cx.listener(
            |this, _, window, cx| {
                if let Some(ed) = this.preview.as_ref().and_then(|p| p.editor.clone()) {
                    ed.update(cx, |e, cx| e.undo_edit(cx));
                    window.focus(&ed.read(cx).focus_handle(cx));
                }
                cx.notify();
            },
        )))
        .child(button("e-redo", tr!("重做", "Redo"), false, can_redo).tooltip(tip(tr!("重做（Ctrl+Y）", "Redo (Ctrl+Y)"))).on_click(cx.listener(
            |this, _, window, cx| {
                if let Some(ed) = this.preview.as_ref().and_then(|p| p.editor.clone()) {
                    ed.update(cx, |e, cx| e.redo_edit(cx));
                    window.focus(&ed.read(cx).focus_handle(cx));
                }
                cx.notify();
            },
        )))
        .child(button("e-save", tr!("保存", "Save"), embedded, !embedded || p.game.is_some()).tooltip(tip(format!("{target} (Ctrl+S)"))).on_click(cx.listener(
            move |this, _, window, cx| {
                save_edit(this, embedded, cx);
                if let Some(ed) = this.preview.as_ref().and_then(|p| p.editor.clone()) {
                    window.focus(&ed.read(cx).focus_handle(cx));
                }
                cx.notify();
            },
        )))
        .when(embedded, |bar| {
            let crack_name = p
                .game
                .as_deref()
                .and_then(|g| embedded_origin_pe(edit, g))
                .as_deref()
                .map_or_else(|| vnab_core::pe_audit::default_crack_name(&edit.saved), vnab_core::pe_audit::default_crack_name);
            bar.child(
                button("e-save-as", tr!("另存为 PE…", "Save PE As…"), false, p.game.is_some())
                    .tooltip(tip(trf!(
                        "选择输出文件夹保存修改后的 PE（默认当前根目录 {crack_name}，保存前自动审查）",
                        "Choose output folder for the patched PE (defaults to {crack_name}; auto-audited before write)"
                    )))
                    .on_click(cx.listener(|this, _, window, cx| {
                        save_embedded_as(this, cx);
                        if let Some(ed) = this.preview.as_ref().and_then(|p| p.editor.clone()) {
                            window.focus(&ed.read(cx).focus_handle(cx));
                        }
                        cx.notify();
                    })),
            )
        })
        .when(!embedded, |bar| {
            bar.child(button("e-build", tr!("保存并回编", "Save and rebuild"), true, p.game.is_some()).tooltip(tip(target)).on_click(cx.listener(
                |this, _, window, cx| {
                    save_edit(this, true, cx);
                    if let Some(ed) = this.preview.as_ref().and_then(|p| p.editor.clone()) {
                        window.focus(&ed.read(cx).focus_handle(cx));
                    }
                    cx.notify();
                },
            )))
        })
        .child(
            button("e-discard", tr!("放弃修改", "Discard changes"), false, p.dirty)
                .tooltip(tip(tr!("回到载入时的内容", "Back to the text as loaded")))
                .on_click(cx.listener(|this, _, window, cx| {
                    discard(this, cx);
                    if let Some(ed) = this.preview.as_ref().and_then(|p| p.editor.clone()) {
                        window.focus(&ed.read(cx).focus_handle(cx));
                    }
                    cx.notify();
                })),
        )
        .child(div().id("e-status").text_size(px(11.5)).text_color(rgb(if p.dirty { warning() } else { tertiary() })).tooltip(tip(banner)).child(format!(
            "{}{} · {} · {cursor_status}",
            if p.dirty { tr!("● 未保存 · ", "● unsaved · ") } else { "" },
            source_name(&p.source),
            trf!("修改 {}", "{} changed", vnab_core::log::items(n, "行", "lines")),
        )))
        .when(on_protected, |b| {
            b.child(
                div()
                    .id("e-tool-readonly")
                    .px(px(6.))
                    .py(px(1.))
                    .rounded(px(4.))
                    .text_size(px(11.))
                    .text_color(rgb(tool_comment()))
                    .bg(rgba((tool_comment() << 8) | 0x20))
                    .tooltip(tip(tr!(
                        "程序生成的说明注释（#! / //! / ;!）只读受保护，不可修改，也不计入修改与差异统计",
                        "Tool-generated comments (#! / //! / ;!) are read-only and excluded from edit/diff counts"
                    )))
                    .child(tr!("程序注释（只读）", "Tool comment (read-only)")),
            )
        });
    Some(bar.border_b_1().border_color(rgb(border())))
}

// ---------------------------------------------------------------------- 顶栏控件

/// 判断给定内容在模式栏里应提供哪些标签（供渲染与单元测试共用）。
fn body_modes(content: &Content, is_font: bool, is_pe: bool, edit_error: &Option<String>) -> Vec<(Mode, &'static str, bool, Option<String>)> {
    let mut modes: Vec<(Mode, &'static str, bool, Option<String>)> = Vec::new();
    match &content.body {
        // 字体：阅读是字体展示页，另有 Hex。
        _ if is_font => modes.push((Mode::Read, tr!("阅读", "Read"), true, None)),
        // PE 可执行文件 / DLL：默认显示 PE 检测页，另有 Hex。
        _ if is_pe => modes.push((Mode::Read, tr!("PE 检测", "PE Inspect"), true, None)),
        // 分层图 / 附带原始结构数据的图片（如 `.pimg` / E-mote）：先放“预览”，附带结构树或文本时加“结构”与“文本”。
        Body::Layered(_) | Body::Image(_) | Body::Animation { .. } if tree_of(content).is_some() || aux_lines_of(content).is_some() => {
            modes.push((Mode::Read, tr!("预览", "Preview"), true, None));
            if tree_of(content).is_some() {
                modes.push((Mode::Tree, tr!("结构", "Structure"), true, Some(tr!("查看原始结构字段树", "Inspect raw structure tree").to_owned())));
            }
            if aux_lines_of(content).is_some() {
                modes.push((Mode::Source, tr!("文本", "Text"), true, Some(tr!("查看原始结构文本", "Inspect raw structure text").to_owned())));
            }
        }
        Body::Layered(_) => {
            modes.push((Mode::Read, tr!("预览", "Preview"), true, None));
        }
        Body::Mesh(_) => {
            modes.push((Mode::Read, tr!("三维模型", "3D Model"), true, None));
            if aux_lines_of(content).is_some() {
                modes.push((Mode::Source, tr!("结构", "Structure"), true, None));
            }
        }
        // Live2D：先放“预览”标签，点 Hex 后可点“预览”随时切回。
        Body::Live2d(_) => modes.push((Mode::Read, tr!("预览", "Preview"), true, None)),
        Body::Text { table, tree, .. } => {
            modes.push((Mode::Read, tr!("阅读", "Read"), true, None));
            if table.is_some() {
                modes.push((Mode::Table, tr!("表格", "Table"), true, None));
            }
            if tree.is_some() {
                modes.push((Mode::Tree, tr!("结构", "Structure"), true, None));
            }
            match (&content.edit, edit_error) {
                (Some(_), Some(err)) => modes.push((Mode::Edit, tr!("修改", "Edit"), false, Some(trf!("不能修改：{err}", "Cannot edit: {err}")))),
                (Some(e), None) => modes.push((Mode::Edit, tr!("修改", "Edit"), true, Some(trf!("保存到 {}", "Saves to {}", e.saved.display())))),
                (None, _) => modes.push((
                    Mode::Edit,
                    tr!("修改", "Edit"),
                    false,
                    Some(
                        tr!(
                            "这个文件不能在这里修改：仅支持游戏封包内的脚本 / 文本、可回写的 exe/dll 内嵌文本，以及游戏外的 UTF-8 文本（只读载荷与工作目录输出不可修改）",
                            "This file cannot be edited here: only scripts / texts inside game archives, patchable exe/dll embedded texts, and UTF-8 text files outside games can be edited (read-only payloads and work-directory outputs cannot)"
                        )
                        .to_owned(),
                    ),
                )),
            }
            if has_composed_image(content) {
                modes.push((
                    Mode::Compose,
                    tr!("合成预览", "Composed"),
                    true,
                    Some(
                        tr!(
                            "此文件是叠图定义文本（非图片文件），点击查看由底图与差分实时叠合的画面",
                            "This is a text definition file (not an image); click to view the live stacked picture"
                        )
                        .to_owned(),
                    ),
                ));
            }
        }
        Body::Info(_) => modes.push((Mode::Read, tr!("信息", "Info"), true, None)),
        _ => {}
    }
    if !content.bytes.is_empty()
        && (!matches!(&content.body, Body::Image(_) | Body::Animation { .. } | Body::Audio(_) | Body::Video(_))
            || matches!(content.body, Body::Animation { .. }) && aux_lines_of(content).is_some())
    {
        modes.push((Mode::Hex, "Hex", true, None));
    }
    modes
}

/// 渲染文本模式切换页签（只读文件将“编辑”页签置灰并提示原因）。
pub fn mode_tabs(this: &Browser, cx: &mut Context<Browser>) -> Div {
    let Some(p) = &this.preview else { return div() };
    let modes = body_modes(&p.content, p.font.is_some(), p.pe.is_some(), &p.edit_error);
    let mut row = div().flex().items_center().gap_1();
    for (m, label, enabled, hint) in modes {
        let id = SharedString::from(format!("mode-{label}"));
        let mut c = if enabled {
            chip(id, label, this.mode == m).on_click(cx.listener(move |this, _, window, cx| {
                if this.mode == m {
                    return;
                }
                let apply = move |this: &mut Browser, cx: &mut Context<Browser>| {
                    this.mode = m;
                    if let Some(p) = &mut this.preview {
                        if m != Mode::Read && p.clock.synced() {
                            p.clock.set_playing(false);
                        }
                        p.sel = None;
                        p.scroll = UniformListScrollHandle::new();
                    }
                    if m == Mode::Edit {
                        let _ = ensure_editor(this, cx);
                    }
                    this.find(false, cx);
                    cx.notify();
                };
                if this.mode == Mode::Edit {
                    this.guard(cx, apply);
                } else {
                    apply(this, cx);
                    if m == Mode::Edit
                        && let Some(ed) = this.preview.as_ref().and_then(|p| p.editor.clone())
                    {
                        window.focus(&ed.read(cx).focus_handle(cx));
                    }
                }
            }))
        } else {
            chip(id, label, false).opacity(0.45).cursor_default()
        };
        if let Some(h) = hint {
            c = c.tooltip(tip(h));
        }
        row = row.child(c);
    }
    // 文本 / 脚本 update 差异块开关：明确保留 update 标识，可切换显示 / 隐藏红绿块，展开时可逐块或全部折叠 / 展开、前后跳转。
    if this.mode == Mode::Read
        && let Some(diff) = p.content.diff.as_deref()
    {
        let diff_lines = match &p.content.body {
            Body::Text { lines, .. } => lines.as_slice(),
            _ => &[],
        };
        let (adds, dels) = diff.stats_for(diff_lines);
        row = row.child(div().w(px(1.)).h(px(16.)).mx(px(4.)).bg(rgb(border())));
        if diff.is_empty() || (adds == 0 && dels == 0) {
            row =
                row.child(chip("update-diff-same", tr!("update · 与原版一致", "update · Unchanged"), false).opacity(0.65).cursor_default().tooltip(tip(trf!(
                    "update（对比 {}）：补丁封包中的文本内容与原版完全一致，无增删行",
                    "update (compared with {}): text in the patch archive is identical to the original, with no changed lines",
                    diff.base
                ))));
        } else {
            let hunks_n = diff.hunks.len();
            let active = p.diff_on && !p.json_on;
            let label = trf!("update 差异 +{adds} -{dels}", "update diff +{adds} -{dels}");
            let tip_text = trf!(
                "update（对比 {}，{} 处变更，+{adds} / -{dels} 行）：点击显示 / 隐藏红绿差异块",
                "update (compared with {}, {} hunks, +{adds} / -{dels} lines): click to show or hide diff blocks",
                diff.base,
                hunks_n
            );
            row = row.child(chip("update-diff-toggle", label, active).tooltip(tip(tip_text)).on_click(cx.listener(|this, _, _, cx| {
                let on = !this.preview.as_ref().is_some_and(|p| p.diff_on && !p.json_on);
                set_diff_on(this, on, cx);
                cx.notify();
            })));
            if active {
                let all_folded = p.diff_folded.len() >= hunks_n;
                row = row
                    .child(chip("diff-prev", "‹", false).tooltip(tip(tr!("上一处差异", "Previous diff hunk"))).on_click(cx.listener(|this, _, _, cx| {
                        jump_diff_hunk(this, -1);
                        cx.notify();
                    })))
                    .child(chip("diff-next", "›", false).tooltip(tip(tr!("下一处差异", "Next diff hunk"))).on_click(cx.listener(|this, _, _, cx| {
                        jump_diff_hunk(this, 1);
                        cx.notify();
                    })))
                    .child(
                        chip("diff-fold-all", if all_folded { tr!("展开红绿块", "Expand diffs") } else { tr!("折叠红绿块", "Fold diffs") }, all_folded)
                            .tooltip(tip(tr!(
                                "全部折叠或展开所有红绿差异块（也可点单个差异块左侧三角单独折展）",
                                "Fold or expand all diff blocks (or click the triangle beside a single block)"
                            )))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                expand_all(this, all_folded);
                                cx.notify();
                            })),
                    );
            }
        }
    }
    // 代码块 / 函数 / 括号全局折展按钮（红绿差异模式由上面的红绿块按钮管理，互不冲突）。
    let diff_active = this.mode == Mode::Read && p.diff_on && !p.json_on && p.content.diff.as_ref().is_some_and(|d| !d.is_empty());
    if matches!(this.mode, Mode::Read | Mode::Source) && !diff_active {
        let rows_check = Rows::new(p, this.mode);
        if rows_check.fold
            && let Some(st) = rows_check.st.as_deref()
            && !st.blocks.is_empty()
        {
            let total_opens = st.opens.len();
            let all_folded = total_opens > 0 && p.folded.len() >= total_opens;
            row = row.child(div().w(px(1.)).h(px(16.)).mx(px(4.)).bg(rgb(border()))).child(
                chip("code-fold-all", if all_folded { tr!("展开全部", "Expand all") } else { tr!("折叠全部", "Fold all") }, all_folded)
                    .tooltip(tip(tr!(
                        "全部折叠或展开函数 / 括号代码块（也可点击行号旁三角或折叠标记单独折展）",
                        "Fold or expand all function / bracket blocks (or click the triangle beside a line)"
                    )))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        expand_all(this, all_folded);
                        cx.notify();
                    })),
            );
        }
    } else if this.mode == Mode::Edit
        && let Some(ed) = p.editor.clone()
        && let Some((total_opens, folded_n)) = ed.read(cx).fold_stats()
    {
        let all_folded = total_opens > 0 && folded_n >= total_opens;
        row = row.child(div().w(px(1.)).h(px(16.)).mx(px(4.)).bg(rgb(border()))).child(
            chip("edit-fold-all", if all_folded { tr!("展开全部", "Expand all") } else { tr!("折叠全部", "Fold all") }, all_folded)
                .tooltip(tip(tr!(
                    "全部折叠或展开函数 / 括号代码块（编辑或光标进入折叠块时会自动展开）",
                    "Fold or expand all function / bracket blocks (auto-expands when editing inside)"
                )))
                .on_click(cx.listener(move |_, _, _, cx| {
                    ed.update(cx, |e, cx| e.set_fold_all(!all_folded, cx));
                })),
        );
    }
    // JSON：阅读视图的开关（格式化，带缩进对齐辅助线；再点回到原文）。读不了的照样能点：显示原文，控制台写哪一行哪一列。
    if let Some(j) = &p.json
        && this.mode == Mode::Read
    {
        let hint = match j {
            Ok(_) if p.json_on => tr!("当前显示格式化 JSON，再次单击切换为原文", "Showing formatted JSON; click again for the raw text").to_owned(),
            Ok(_) => tr!("按层级缩进显示，带对齐辅助线（只改显示，不改文件）", "Indent by level, with guides (display only; the file is unchanged)").to_owned(),
            Err(e) => trf!("无法解析 JSON，显示原文：{e}", "Not readable as JSON, shown as is: {e}"),
        };
        let c = chip("json-pretty", tr!("格式化 JSON", "Format JSON"), p.json_on)
            .when(j.is_err(), |s| s.text_color(rgb(danger())))
            .tooltip(tip(hint))
            .on_click(cx.listener(|this, _, _, cx| {
                let on = !this.preview.as_ref().is_some_and(|p| p.json_on);
                set_json(this, on, cx);
                cx.notify();
            }));
        row = row.child(div().w(px(1.)).h(px(16.)).mx(px(4.)).bg(rgb(border()))).child(c);
    }
    row
}

/// 格式化 JSON 开 / 关。无法解析的：仍显示原文，控制台写出哪一行哪一列、什么问题。开关留到下一个 JSON 文件。
pub fn set_json(this: &mut Browser, on: bool, cx: &mut Context<Browser>) {
    this.json_pretty = on;
    this.settings.json_pretty = on;
    this.save_settings();
    let Some(p) = &mut this.preview else { return };
    let failed = match &p.json {
        Some(Err(e)) if on => Some(json_failed(&p.content.name, e)),
        _ => None,
    };
    p.json_on = on && matches!(p.json, Some(Ok(_)));
    if p.json_on {
        p.diff_on = false;
    }
    p.sel = None;
    // 格式化前后行不一样，折叠按行记，清掉。
    if !p.folded.is_empty() {
        p.folded.clear();
        p.folded_rev = p.folded_rev.wrapping_add(1);
    }
    p.scroll = UniformListScrollHandle::new();
    if let Some(l) = failed {
        this.put(l);
    }
    find(this, 0, cx);
}

/// 控制台的一行：JSON 读不了（第几行第几列）。
#[must_use]
pub fn json_failed(name: &str, e: &super::json::Error) -> Line {
    Line::warn(Cat::Preview, trf!("无法解析 JSON，显示原文：{e}", "Not readable as JSON, shown as is: {e}"))
        .value(name.rsplit(['\\', '/']).next().unwrap_or(name).to_owned())
}

/// 渲染预览搜索栏：含 ↑↓ 切换、命中计数/“无匹配”提示，支持 Shift+Enter 反向跳转。
pub fn search_bar(this: &Browser, cx: &mut Context<Browser>) -> AnyElement {
    let Some(p) = &this.preview else { return div().into_any_element() };
    let searchable = match (&p.content.body, this.mode) {
        (_, Mode::Hex) => true,
        _ if p.font.is_some() || p.pe.is_some() => false,
        (Body::Text { .. }, Mode::Compose) => false,
        (Body::Text { .. } | Body::Info(_), _) => true,
        (Body::Mesh(_) | Body::Layered(_) | Body::Animation { .. }, Mode::Tree | Mode::Source) => true,
        _ => false,
    };
    if !searchable {
        return div().into_any_element();
    }
    let status = if this.search_text.is_empty() {
        None
    } else if p.hits.is_empty() {
        Some(div().text_size(px(11.)).text_color(rgb(danger())).child(tr!("没有匹配", "No match")))
    } else {
        Some(div().text_size(px(11.)).text_color(rgb(secondary())).child(format!("{}/{}", p.hit + 1, p.hits.len())))
    };
    div()
        .key_context("PreviewSearch")
        .on_action(cx.listener(|this, _: &FindPrevious, _, cx| {
            find(this, -1, cx);
            cx.notify();
        }))
        .flex()
        .items_center()
        .gap_1()
        .child(div().w(px(200.)).child(this.search.clone()))
        .child(chip("find-prev", "↑", false).tooltip(tip(tr!("上一个（Shift+Enter）", "Previous (Shift+Enter)"))).on_click(cx.listener(|this, _, _, cx| {
            find(this, -1, cx);
            cx.notify();
        })))
        .child(chip("find-next", "↓", false).tooltip(tip(tr!("下一个（Enter）", "Next (Enter)"))).on_click(cx.listener(|this, _, _, cx| {
            find(this, 1, cx);
            cx.notify();
        })))
        .children(status)
        .into_any_element()
}

/// 渲染带可拖拽分隔线的表格/树表头（双击分隔线自适应列宽）。
fn columns_header(this: &Browser, cx: &mut Context<Browser>) -> Option<Div> {
    let p = this.preview.as_ref()?;
    let mode = this.mode;
    let (names, widths): (Vec<String>, &[f32]) = match (&p.content.body, mode) {
        (Body::Text { table: Some(t), .. }, Mode::Table) => (t.headers(), &p.table_w),
        (_, Mode::Tree) if tree_of(&p.content).is_some() => {
            let t = tree_of(&p.content)?;
            let mut h = vec![tr!("类型", "Type").to_owned(), tr!("字段 / 下标", "Field / Index").to_owned(), tr!("值", "Value").to_owned()];
            if t.has_note {
                h.push(tr!("注释", "Comment").to_owned());
            }
            (h, &p.tree_w)
        }
        _ => return None,
    };
    let off = f32::from(p.scroll.0.borrow().base_handle.offset().x);
    let mut row = div().flex().ml(px(PAD + off)).whitespace_nowrap();
    for (c, name) in names.into_iter().enumerate() {
        let w = widths.get(c).copied().unwrap_or(120.0);
        row = row.child(
            div()
                .relative()
                .flex_none()
                .w(px(w))
                .h(px(24.))
                .flex()
                .items_center()
                .overflow_hidden()
                .text_size(px(11.5))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(rgb(secondary()))
                .child(name)
                .child(
                    div()
                        .id(("col-handle", c))
                        .absolute()
                        .right_0()
                        .top_0()
                        .h_full()
                        .w(px(7.))
                        .flex()
                        .justify_center()
                        .cursor(CursorStyle::ResizeLeftRight)
                        .child(div().w(px(1.)).h_full().my(px(4.)).bg(rgb(border())))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, ev: &MouseDownEvent, window, cx| {
                                cx.stop_propagation();
                                if ev.click_count >= 2 {
                                    auto_width(this, c, window);
                                } else if let Some(p) = &mut this.preview {
                                    p.drag = Some(super::Drag::Column { col: c, x: f32::from(ev.position.x), width: w });
                                }
                                cx.notify();
                            }),
                        ),
                ),
        );
    }
    Some(div().border_b_1().border_color(rgb(border())).overflow_hidden().child(row))
}

/// 将第 `c` 列列宽适配到前 3000 行中的最宽内容。
fn auto_width(this: &mut Browser, c: usize, window: &Window) {
    let mode = this.mode;
    let Some(p) = &mut this.preview else { return };
    let w = {
        let rows = Rows::new(p, mode);
        let mut w: f32 = 40.0;
        for r in 0..rows.len().min(3000) {
            let text = rows.cells(r).get(c).cloned().unwrap_or_default();
            let extra = rows.boxes(r).get(c).map_or(0.0, |b| b.2);
            if let Some(l) = shape(&text, window) {
                w = w.max(f32::from(l.width()) + extra + 14.0);
            }
        }
        w.min(2000.0)
    };
    let ws = if mode == Mode::Tree { &mut p.tree_w } else { &mut p.table_w };
    if let Some(x) = ws.get_mut(c) {
        *x = w;
    }
}

// ---------------------------------------------------------------------- 行渲染

fn slice_range(range: Option<Range<usize>>, s: usize, e: usize) -> Option<Range<usize>> {
    let r = range?;
    let a = r.start.max(s);
    let b = r.end.min(e);
    (a < b).then(|| a - s..b - s)
}

fn slice_ranges(ranges: &[Range<usize>], s: usize, e: usize) -> Vec<Range<usize>> {
    ranges
        .iter()
        .filter_map(|r| {
            let a = r.start.max(s);
            let b = r.end.min(e);
            (a < b).then(|| a - s..b - s)
        })
        .collect()
}

/// 将选区（蓝底）、配对括号（淡色底）与内联文本控制符（琥珀色前景 + 柔和底）合并为严格升序、互不重叠的高亮区间。
fn slice_syntax(spans: &[(Range<usize>, super::syntax::SyntaxKind)], s: usize, e: usize) -> Vec<(Range<usize>, super::syntax::SyntaxKind)> {
    spans
        .iter()
        .filter_map(|(r, k)| {
            let a = r.start.max(s);
            let b = r.end.min(e);
            (a < b).then_some((a - s..b - s, *k))
        })
        .collect()
}

fn build_highlights(
    text_len: usize, span: Option<Range<usize>>, pairs: &[Range<usize>], ctrls: &[Range<usize>], syntax: &[(Range<usize>, super::syntax::SyntaxKind)],
    on_diff: bool,
) -> Vec<(Range<usize>, HighlightStyle)> {
    let sel = span.and_then(|r| {
        let s = r.start.min(text_len);
        let e = r.end.min(text_len);
        (s < e).then_some(s..e)
    });
    if sel.is_none() && pairs.is_empty() && ctrls.is_empty() && syntax.is_empty() {
        return Vec::new();
    }
    if sel.is_none() && pairs.is_empty() && ctrls.is_empty() {
        return syntax
            .iter()
            .filter_map(|(r, k)| {
                let s = r.start.min(text_len);
                let e = r.end.min(text_len);
                (s < e).then_some((s..e, HighlightStyle { color: Some(rgb(k.color(on_diff)).into()), ..Default::default() }))
            })
            .collect();
    }
    if sel.is_none() && pairs.is_empty() && syntax.is_empty() {
        return ctrls
            .iter()
            .filter_map(|r| {
                let s = r.start.min(text_len);
                let e = r.end.min(text_len);
                (s < e).then_some((
                    s..e,
                    HighlightStyle { color: Some(rgb(ctrl_fg()).into()), background_color: Some(rgba(ctrl_bg()).into()), ..Default::default() },
                ))
            })
            .collect();
    }
    let mut pts = Vec::with_capacity(2 + pairs.len() * 2 + ctrls.len() * 2 + syntax.len() * 2);
    if let Some(r) = &sel {
        pts.push(r.start);
        pts.push(r.end);
    }
    for r in pairs {
        let s = r.start.min(text_len);
        let e = r.end.min(text_len);
        if s < e {
            pts.push(s);
            pts.push(e);
        }
    }
    for r in ctrls {
        let s = r.start.min(text_len);
        let e = r.end.min(text_len);
        if s < e {
            pts.push(s);
            pts.push(e);
        }
    }
    for (r, _) in syntax {
        let s = r.start.min(text_len);
        let e = r.end.min(text_len);
        if s < e {
            pts.push(s);
            pts.push(e);
        }
    }
    pts.sort_unstable();
    pts.dedup();
    let mut out: Vec<(Range<usize>, HighlightStyle)> = Vec::new();
    let mut prev_flags: Option<(bool, bool, bool, Option<super::syntax::SyntaxKind>)> = None;
    for w in pts.windows(2) {
        let (a, b) = (w[0], w[1]);
        if a >= b {
            continue;
        }
        let in_sel = sel.as_ref().is_some_and(|r| a >= r.start && b <= r.end);
        let in_pair = pairs.iter().any(|r| a >= r.start && b <= r.end);
        let in_ctrl = ctrls.iter().any(|r| a >= r.start && b <= r.end);
        let syn_kind = syntax.iter().find(|(r, _)| a >= r.start && b <= r.end).map(|(_, k)| *k);
        if !in_sel && !in_pair && !in_ctrl && syn_kind.is_none() {
            prev_flags = None;
            continue;
        }
        let flags = (in_sel, in_pair, in_ctrl, syn_kind);
        if prev_flags == Some(flags)
            && let Some(last) = out.last_mut()
            && last.0.end == a
        {
            last.0.end = b;
            continue;
        }
        let color = if in_ctrl { Some(rgb(ctrl_fg()).into()) } else { syn_kind.map(|k| rgb(k.color(on_diff)).into()) };
        let background_color = if in_sel {
            Some(rgba(0x0a84ff66).into())
        } else if in_pair {
            Some(rgba(bracket_pair()).into())
        } else if in_ctrl {
            Some(rgba(ctrl_bg()).into())
        } else {
            None
        };
        out.push((a..b, HighlightStyle { color, background_color, ..Default::default() }));
        prev_flags = Some(flags);
    }
    out
}

/// 在已按 4 列制表位展开的文本上构建 `StyledText`。
fn seg_expanded(
    text: SharedString, span: Option<Range<usize>>, pairs: &[Range<usize>], ctrls: &[Range<usize>], syntax: &[(Range<usize>, super::syntax::SyntaxKind)],
    on_diff: bool,
) -> StyledText {
    let hl = build_highlights(text.len(), span, pairs, ctrls, syntax, on_diff);
    let t = StyledText::new(text);
    if hl.is_empty() { t } else { t.with_highlights(hl) }
}

/// 一段文字（自动展开 `\t` 到 4 列制表位）：选区、配对括号、内联控制符与语法着色。
fn seg_with(
    text: String, span: Option<Range<usize>>, pairs: &[Range<usize>], ctrls: &[Range<usize>], syntax: &[(Range<usize>, super::syntax::SyntaxKind)],
    on_diff: bool,
) -> StyledText {
    let exp = super::tabs::ExpandedLine::from_owned(text);
    let span = span.map(|r| exp.map_range(r));
    let pairs: Vec<Range<usize>> = pairs.iter().map(|r| exp.map_range(r.clone())).collect();
    let ctrls: Vec<Range<usize>> = ctrls.iter().map(|r| exp.map_range(r.clone())).collect();
    let syntax: Vec<(Range<usize>, super::syntax::SyntaxKind)> = syntax.iter().map(|(r, k)| (exp.map_range(r.clone()), *k)).collect();
    seg_expanded(exp.text, span, &pairs, &ctrls, &syntax, on_diff)
}

/// 结构化文本的一行，先展开 `\t` 为 4 列制表位空格，再按精确视觉列放置缩进辅助线与语法/选区高亮。
#[allow(clippy::too_many_arguments)]
fn guided(
    txt: String, sel: Option<Range<usize>>, guides: &[(usize, bool)], pairs: &[Range<usize>], ctrls: &[Range<usize>],
    syntax: &[(Range<usize>, super::syntax::SyntaxKind)], color: u32, on_diff: bool,
) -> Div {
    let exp = super::tabs::ExpandedLine::from_owned(txt);
    let lead = exp.leading_spaces();
    let sel = sel.map(|r| exp.map_range(r));
    let pairs: Vec<Range<usize>> = pairs.iter().map(|r| exp.map_range(r.clone())).collect();
    let ctrls: Vec<Range<usize>> = ctrls.iter().map(|r| exp.map_range(r.clone())).collect();
    let syntax: Vec<(Range<usize>, super::syntax::SyntaxKind)> = syntax.iter().map(|(r, k)| (exp.map_range(r.clone()), *k)).collect();
    let mut mapped: Vec<(usize, bool)> = Vec::new();
    for &(cols, active) in guides {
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
    let guides = mapped;
    let disp: &str = exp.text.as_ref();
    let part = |range: Range<usize>| slice_range(sel.clone(), range.start, range.end);
    let local_pairs = |range: &Range<usize>| slice_ranges(&pairs, range.start, range.end);
    let local_ctrls = |range: &Range<usize>| slice_ranges(&ctrls, range.start, range.end);
    let local_syn = |range: &Range<usize>| slice_syntax(&syntax, range.start, range.end);
    let mut line = div().flex_none().h(px(ROW)).flex().items_center().text_color(rgb(color));
    let first = guides.first().map_or(disp.len(), |g| g.0);
    if first > 0 {
        let r = 0..first;
        line = line.child(seg_expanded(
            SharedString::from(disp.get(r.clone()).unwrap_or_default().to_owned()),
            part(r.clone()),
            &local_pairs(&r),
            &local_ctrls(&r),
            &local_syn(&r),
            on_diff,
        ));
    }
    for (k, &(at, active)) in guides.iter().enumerate() {
        let end = guides.get(k + 1).map_or(disp.len(), |g| g.0);
        let r = at..end;
        let piece = SharedString::from(disp.get(r.clone()).unwrap_or_default().to_owned());
        line = line.child(
            div()
                .relative()
                .flex_none()
                .h(px(ROW))
                .flex()
                .items_center()
                .child(seg_expanded(piece, part(r.clone()), &local_pairs(&r), &local_ctrls(&r), &local_syn(&r), on_diff))
                .child(div().absolute().left_0().top_0().h(px(ROW)).w(px(1.)).bg(rgba(if active { guide_active() } else { guide() }))),
        );
    }
    line
}
fn column_color(t: &Table, c: usize) -> u32 {
    match (t.kind, c) {
        (_, 0) => tertiary(),
        (TableKind::Grid, _) => text(),
        (_, 1) => accent_text(),
        (_, 2) => warning(),
        (_, 4) => secondary(),
        _ => text(),
    }
}

fn row_el(this: &Browser, p: &Preview, rows: &Rows, vmap: Option<&VisualMap>, vis_idx: usize, scroll_x: f32, cx: &mut Context<Browser>) -> AnyElement {
    let (row, vr_opt) = match vmap {
        Some(vm) => {
            let Some(&vr) = vm.vrows.get(vis_idx) else { return div().into_any_element() };
            (vr.row, Some(vr))
        }
        None => (vis_idx, None),
    };
    let is_cont = vr_opt.is_some_and(|vr| vr.sub > 0);
    let mode = this.mode;
    let key = rows.node(row).unwrap_or(row);
    let hit_now = p.hits.get(p.hit) == Some(&key);
    let found = !hit_now && p.hits.binary_search(&key).is_ok();
    let modified = (mode == Mode::Edit && p.origin.get(row).is_some_and(|o| o.is_none_or(|o| p.base.get(o) != p.lines.get(row))))
        || (mode == Mode::Hex && p.hex_edit.as_ref().is_some_and(|he| hex_row_modified(&p.content.bytes, &he.bytes, row)));
    let zebra = matches!(mode, Mode::Table | Mode::Tree) && row % 2 == 1;
    let mut el = div()
        .id(vis_idx)
        .relative()
        .h(px(ROW))
        .flex()
        .items_center()
        .pr(px(PAD.max(crate::scrollbar::GUTTER)))
        .whitespace_nowrap()
        .font_family(MONO_FONT)
        .text_size(px(FONT))
        .when(zebra, |s| s.bg(rgba(hover())))
        .when(modified, |s| s.bg(rgba((success() << 8) | 0x30)))
        .when(found, |s| s.bg(rgba(0xffd60a1c)))
        .when(hit_now, |s| s.bg(rgba(0xffd60a44)));
    let cells = rows.cells(row);
    let boxes = rows.boxes(row);
    let span = |c: usize, t: &str| p.sel.as_ref().and_then(|s| cell_span(s, row, c, t));
    match &rows.kind {
        Kind::Lines(_) | Kind::Hex(_, _) => {
            let line = rows.line_of(row);
            // 折叠三角：这一行开头一个跨行的块（阅读视图）。
            let block = rows.st.as_ref().filter(|_| rows.fold).and_then(|s| s.block_at(line)).cloned();
            let folded = block.is_some() && p.folded.contains(&line);
            let hex_editing = (mode == Mode::Hex)
                .then(|| p.hex_edit.as_ref().and_then(|h| h.row_edit.as_ref()).filter(|(r, _, _)| *r == row).map(|(_, e, _)| e.clone()))
                .flatten();
            let full_txt = cells.into_iter().next().unwrap_or_default();
            let (slice_start, slice_end) = match vr_opt {
                Some(vr) => {
                    let s = (vr.start as usize).min(full_txt.len());
                    let e = (vr.end as usize).clamp(s, full_txt.len());
                    (s, e)
                }
                None => (0, full_txt.len()),
            };
            let piece = full_txt.get(slice_start..slice_end).unwrap_or_default().to_owned();
            let is_last_sub = slice_end == full_txt.len();
            let text_pad = rows.gutter + PAD;
            let content = match hex_editing {
                Some(input) => div()
                    .pl(px(text_pad))
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(div().text_color(rgb(tertiary())).child(format!("{:08X}", row * 16)))
                    .child(div().w(px(520.)).child(input))
                    .into_any_element(),
                None => {
                    let sp = slice_range(span(0, &full_txt), slice_start, slice_end);
                    let syntax_lang = rows.syntax;
                    let lk = if matches!(rows.kind, Kind::Lines(_)) { super::markup::line_kind(&full_txt) } else { super::markup::LineKind::Normal };
                    let fg = line_color(lk);
                    let (ctrls, syn) = if matches!(rows.kind, Kind::Lines(_)) && lk == super::markup::LineKind::Normal {
                        if syntax_lang.is_code() {
                            (Vec::new(), slice_syntax(&super::syntax::highlight_line(syntax_lang, &full_txt), slice_start, slice_end))
                        } else {
                            (slice_ranges(&super::markup::control_spans(&full_txt), slice_start, slice_end), Vec::new())
                        }
                    } else {
                        (Vec::new(), Vec::new())
                    };
                    match &rows.st {
                        Some(st) => {
                            // 光标所在的块：它那条辅助线稍亮，它的一对括号高亮。
                            let caret = p.sel.as_ref().map(|s| rows.line_of(s.head.row));
                            let current = caret.and_then(|c| st.current(c));
                            let mut pairs = Vec::new();
                            if let Some(b) = current.and_then(|k| st.blocks.get(k))
                                && b.pair
                            {
                                if b.open == line {
                                    pairs.push(b.open_at..b.open_at + 1);
                                }
                                if b.close == line {
                                    pairs.push(b.close_at..b.close_at + 1);
                                }
                            }
                            let local_pairs = slice_ranges(&pairs, slice_start, slice_end);
                            let mut body = if is_cont {
                                div().flex_none().h(px(ROW)).flex().items_center().text_color(rgb(fg)).child(seg_with(
                                    piece,
                                    sp,
                                    &local_pairs,
                                    &ctrls,
                                    &syn,
                                    false,
                                ))
                            } else {
                                let guides: Vec<(usize, bool)> = st.guides(line).into_iter().map(|(at, k)| (at, Some(k) == current)).collect();
                                guided(piece, sp, &guides, &local_pairs, &ctrls, &syn, fg, false)
                            };
                            if let (true, true, Some(b)) = (folded, is_last_sub, &block) {
                                let close = if b.pair {
                                    match &rows.kind {
                                        Kind::Lines(l) => l.get(b.close).map(|s| s.trim().to_owned()).unwrap_or_default(),
                                        _ => String::new(),
                                    }
                                } else {
                                    String::new()
                                };
                                body = body.child(
                                    div()
                                        .id(("unfold-pill", line))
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
                                                toggle_fold(this, line);
                                                cx.notify();
                                            }),
                                        ),
                                );
                                if !close.is_empty() {
                                    body = body.child(div().flex_none().ml(px(4.)).text_color(rgb(text())).child(close));
                                }
                            }
                            body.pl(px(text_pad)).into_any_element()
                        }
                        None => div().flex_none().pl(px(text_pad)).text_color(rgb(fg)).child(seg_with(piece, sp, &[], &ctrls, &syn, false)).into_any_element(),
                    }
                }
            };
            el = el.child(content);
            // 横向滚动时通过 `scroll_x` 固定左侧行号与折叠栏（带实底色与右边框，后画盖在滚过的文字上）。
            if rows.gutter > 0.0 {
                let mut g = div()
                    .absolute()
                    .left(px(scroll_x))
                    .top_0()
                    .h(px(ROW))
                    .w(px(rows.gutter + PAD))
                    .pl(px(PAD))
                    .pr(px(4.))
                    .bg(rgb(background()))
                    .when(scroll_x > 0.5, |s| s.border_r_1().border_color(rgb(border())))
                    .flex()
                    .items_center();
                if !is_cont {
                    if rows.fold {
                        let mut tri = div()
                            .id(("fold", line))
                            .flex_none()
                            .w(px(FOLD_W))
                            .h(px(ROW - 2.))
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded(px(3.))
                            .text_size(px(11.))
                            .text_color(rgb(if folded { accent_text() } else { secondary() }));
                        if block.is_some() {
                            tri = tri
                                .cursor_pointer()
                                .hover(|s| s.text_color(rgb(text())).bg(rgba(hover())))
                                .child(if folded { "▸" } else { "▾" })
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        toggle_fold(this, line);
                                        cx.notify();
                                    }),
                                );
                        }
                        g = g.child(tri);
                    }
                    g = g.child(div().text_color(rgb(if modified { success() } else { tertiary() })).child(format!(
                        "{}{}",
                        if modified { "●" } else { "" },
                        line + 1
                    )));
                }
                el = el.child(g);
            }
        }
        Kind::Diff(dv) => {
            if let Some(dr) = dv.rows.get(row) {
                let text_pad = rows.gutter + PAD;
                let (row_bg, bar_color, mark_char, mark_color, line_no, fold_hunk) = match dr.kind {
                    DiffRowKind::Same { new_no } => (None, None, " ", tertiary(), new_no + 1, None),
                    DiffRowKind::Removed { hunk, first, old_no, .. } => {
                        (Some(diff_del_bg()), Some(diff_del_bar()), "-", diff_del_bar(), old_no + 1, first.then_some((hunk, false)))
                    }
                    DiffRowKind::Added { hunk, first, new_no } => {
                        (Some(diff_add_bg()), Some(diff_add_bar()), "+", diff_add_bar(), new_no + 1, first.then_some((hunk, false)))
                    }
                    DiffRowKind::Folded { hunk, new_start, .. } => (Some(hover()), None, "±", secondary(), new_start + 1, Some((hunk, true))),
                };
                if !hit_now
                    && !found
                    && let Some(bg) = row_bg
                {
                    el = el.bg(rgba(bg));
                }
                let content = match dr.kind {
                    DiffRowKind::Folded { hunk, added, removed, .. } => {
                        let mut pill = div()
                            .id(("diff-unfold", hunk))
                            .flex_none()
                            .pl(px(text_pad))
                            .h(px(ROW))
                            .flex()
                            .items_center()
                            .gap(px(6.))
                            .cursor_pointer()
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    toggle_diff_hunk(this, hunk, cx);
                                    cx.notify();
                                }),
                            );
                        if removed > 0 {
                            pill = pill.child(
                                div()
                                    .px(px(5.))
                                    .rounded(px(3.))
                                    .bg(rgba(diff_del_bg()))
                                    .text_size(px(11.))
                                    .text_color(rgb(diff_del_bar()))
                                    .child(format!("-{removed}")),
                            );
                        }
                        if added > 0 {
                            pill = pill.child(
                                div()
                                    .px(px(5.))
                                    .rounded(px(3.))
                                    .bg(rgba(diff_add_bg()))
                                    .text_size(px(11.))
                                    .text_color(rgb(diff_add_bar()))
                                    .child(format!("+{added}")),
                            );
                        }
                        pill.child(div().text_size(px(11.5)).text_color(rgb(secondary())).child(dr.text.clone())).into_any_element()
                    }
                    _ => {
                        let full_txt = cells.into_iter().next().unwrap_or_default();
                        let (slice_start, slice_end) = match vr_opt {
                            Some(vr) => {
                                let s = (vr.start as usize).min(full_txt.len());
                                let e = (vr.end as usize).clamp(s, full_txt.len());
                                (s, e)
                            }
                            None => (0, full_txt.len()),
                        };
                        let piece = full_txt.get(slice_start..slice_end).unwrap_or_default().to_owned();
                        let sp = slice_range(span(0, &full_txt), slice_start, slice_end);
                        let syntax_lang = rows.syntax;
                        let lk = super::markup::line_kind(&full_txt);
                        let on_diff = !matches!(dr.kind, DiffRowKind::Same { .. });
                        let (ctrls, syn) = if lk == super::markup::LineKind::Normal {
                            if syntax_lang.is_code() {
                                (Vec::new(), slice_syntax(&super::syntax::highlight_line(syntax_lang, &full_txt), slice_start, slice_end))
                            } else {
                                (slice_ranges(&super::markup::control_spans(&full_txt), slice_start, slice_end), Vec::new())
                            }
                        } else {
                            (Vec::new(), Vec::new())
                        };
                        let fg = match dr.kind {
                            DiffRowKind::Same { .. } => line_color(lk),
                            _ if lk == super::markup::LineKind::Comment => text(),
                            _ => line_color(lk),
                        };
                        match &rows.st {
                            Some(st) => {
                                let caret = p.sel.as_ref().and_then(|s| dv.rows.get(s.head.row)).and_then(|r| match r.kind {
                                    DiffRowKind::Same { new_no } | DiffRowKind::Added { new_no, .. } => Some(new_no),
                                    _ => None,
                                });
                                let current = caret.and_then(|c| st.current(c));
                                let (raw_guides, pairs) = match dr.kind {
                                    DiffRowKind::Same { new_no } | DiffRowKind::Added { new_no, .. } => {
                                        let mut pairs = Vec::new();
                                        if let Some(b) = current.and_then(|k| st.blocks.get(k))
                                            && b.pair
                                        {
                                            if b.open == new_no {
                                                pairs.push(b.open_at..b.open_at + 1);
                                            }
                                            if b.close == new_no {
                                                pairs.push(b.close_at..b.close_at + 1);
                                            }
                                        }
                                        (st.guides(new_no), pairs)
                                    }
                                    DiffRowKind::Removed { new_at, .. } => (st.guides_before(new_at), Vec::new()),
                                    DiffRowKind::Folded { .. } => (Vec::new(), Vec::new()),
                                };
                                let local_pairs = slice_ranges(&pairs, slice_start, slice_end);
                                if is_cont {
                                    div()
                                        .flex_none()
                                        .pl(px(text_pad))
                                        .h(px(ROW))
                                        .flex()
                                        .items_center()
                                        .text_color(rgb(fg))
                                        .child(seg_with(piece, sp, &local_pairs, &ctrls, &syn, on_diff))
                                        .into_any_element()
                                } else {
                                    let guides: Vec<(usize, bool)> = raw_guides.into_iter().map(|(at, k)| (at, Some(k) == current)).collect();
                                    guided(piece, sp, &guides, &local_pairs, &ctrls, &syn, fg, on_diff).pl(px(text_pad)).into_any_element()
                                }
                            }
                            None => {
                                div().flex_none().pl(px(text_pad)).text_color(rgb(fg)).child(seg_with(piece, sp, &[], &ctrls, &syn, on_diff)).into_any_element()
                            }
                        }
                    }
                };
                el = el.child(content);
                // 固定左侧行号、折叠三角与红绿左标栏。
                let mut g = div()
                    .absolute()
                    .left(px(scroll_x))
                    .top_0()
                    .h(px(ROW))
                    .w(px(rows.gutter + PAD))
                    .pl(px(PAD))
                    .pr(px(4.))
                    .bg(rgb(background()))
                    .when(scroll_x > 0.5, |s| s.border_r_1().border_color(rgb(border())))
                    .flex()
                    .items_center();
                if let Some(bg) = row_bg {
                    g = g.child(div().absolute().inset_0().bg(rgba(bg)));
                }
                if let Some(bar) = bar_color {
                    g = g.child(div().absolute().left_0().top_0().h(px(ROW)).w(px(3.)).bg(rgb(bar)));
                }
                if !is_cont {
                    let mut tri = div().id(("dfold", row)).flex_none().w(px(FOLD_W)).text_size(px(9.)).text_color(rgb(secondary()));
                    if let Some((hunk, folded)) = fold_hunk {
                        tri = tri.cursor_pointer().hover(|s| s.text_color(rgb(text()))).child(if folded { "▸" } else { "▾" }).on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                toggle_diff_hunk(this, hunk, cx);
                                cx.notify();
                            }),
                        );
                    }
                    g = g
                        .child(tri)
                        .child(div().flex_none().w(px(12.)).font_weight(FontWeight::SEMIBOLD).text_color(rgb(mark_color)).child(mark_char))
                        .child(div().text_color(rgb(tertiary())).child(line_no.to_string()));
                }
                el = el.child(g);
            }
        }
        Kind::Table(t) => {
            el = el.pl(px(PAD));
            for (c, full_text) in cells.into_iter().enumerate() {
                let w = boxes.get(c).map_or(120.0, |b| b.1);
                let sp_full = span(c, &full_text);
                let is_script_args = t.kind == TableKind::Script && c == 3;
                let (ctrls_full, syn_full) = if is_script_args {
                    (Vec::new(), super::syntax::highlight_asm_operands(&full_text))
                } else if c > 0 {
                    (super::markup::control_spans(&full_text), Vec::new())
                } else {
                    (Vec::new(), Vec::new())
                };
                let rendered = match (vmap, vr_opt) {
                    (Some(vm), Some(vr)) => {
                        let cols = vm.cell_cols(rows, row, c);
                        match super::wrap::wrap_ranges(&full_text, cols).into_iter().nth(usize::from(vr.sub)) {
                            Some(r) => {
                                let piece = full_text.get(r.clone()).unwrap_or_default().to_owned();
                                let sp = slice_range(sp_full, r.start, r.end);
                                let ctrls = slice_ranges(&ctrls_full, r.start, r.end);
                                let syn = slice_syntax(&syn_full, r.start, r.end);
                                seg_with(piece, sp, &[], &ctrls, &syn, false)
                            }
                            None => StyledText::new(String::new()),
                        }
                    }
                    _ => seg_with(full_text, sp_full, &[], &ctrls_full, &syn_full, false),
                };
                el = el.child(div().flex_none().w(px(w)).pr(px(8.)).overflow_hidden().text_color(rgb(column_color(t, c))).child(rendered));
            }
        }
        Kind::Tree(tree, vis) => {
            el = el.pl(px(PAD));
            let i = vis.get(row).copied().unwrap_or(0);
            let node = tree.nodes.get(i);
            let container = node.is_some_and(|n| n.container(i));
            let depth = node.map_or(0, |n| n.depth);
            let open = p.tree_open.contains(&i);
            for (c, full_txt) in cells.into_iter().enumerate() {
                let w = boxes.get(c).map_or(120.0, |b| b.1);
                let sp_full = span(c, &full_txt);
                let ctrls_full = if c >= 2 { super::markup::control_spans(&full_txt) } else { Vec::new() };
                let color = match c {
                    0 | 3 => tertiary(),
                    1 if container => accent_text(),
                    _ => text(),
                };
                let mut cell = div().flex_none().w(px(w)).pr(px(8.)).overflow_hidden().flex().text_color(rgb(color));
                if c == 1 {
                    let mut tri = div().id(("tw", vis_idx)).flex_none().w(px(INDENT)).text_color(rgb(secondary())).child(if !is_cont && container {
                        if open { "▾" } else { "▸" }
                    } else {
                        ""
                    });
                    if !is_cont && container {
                        tri = tri.cursor_pointer().hover(|s| s.text_color(rgb(text()))).on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                toggle_node(this, i);
                                cx.notify();
                            }),
                        );
                    }
                    cell = cell.child(div().flex_none().w(px(f32::from(depth) * INDENT))).child(tri);
                }
                let rendered = match (vmap, vr_opt) {
                    (Some(vm), Some(vr)) => {
                        let cols = vm.cell_cols(rows, row, c);
                        match super::wrap::wrap_ranges(&full_txt, cols).into_iter().nth(usize::from(vr.sub)) {
                            Some(r) => {
                                let piece = full_txt.get(r.clone()).unwrap_or_default().to_owned();
                                let sp = slice_range(sp_full, r.start, r.end);
                                let ctrls = slice_ranges(&ctrls_full, r.start, r.end);
                                seg_with(piece, sp, &[], &ctrls, &[], false)
                            }
                            None => StyledText::new(String::new()),
                        }
                    }
                    _ => seg_with(full_txt, sp_full, &[], &ctrls_full, &[], false),
                };
                el = el.child(cell.child(rendered));
            }
        }
        Kind::None => {}
    }
    el.into_any_element()
}

/// 文本滚动条上的刻度（按 `MarksKey` 缓存在 `Preview::marks_cache`，避免每帧扫描 130 万行 Hex 或上万行文本）。
fn marks_cached(mode: Mode, p: &Preview, rows: &Rows, vmap: Option<&VisualMap>) -> Rc<Vec<crate::scrollbar::Mark>> {
    use crate::scrollbar::Mark;
    let hex_rev = p.hex_edit.as_ref().map_or(0, |h| h.rev.wrapping_add(1));
    let n = rows.len();
    let v_total = vmap.map_or(n, |vm| vm.vrows.len());
    let key: MarksKey =
        (mode, p.lines_rev, hex_rev, p.json_on, p.diff_on, p.diff_rev, p.folded_rev, p.hits_rev, p.hit, crate::theme::is_dark(), vmap.is_some(), v_total);
    if let Some((k, cached)) = p.marks_cache.borrow().as_ref()
        && *k == key
    {
        return cached.clone();
    }
    if v_total == 0 {
        let empty = Rc::default();
        *p.marks_cache.borrow_mut() = Some((key, Rc::clone(&empty)));
        return empty;
    }
    let at = |r: usize| {
        let vr = vmap.map_or(r, |vm| vm.first_vis(r));
        (vr as f32 + 0.5) / v_total as f32
    };
    let mut v = Vec::new();
    if mode == Mode::Edit && p.dirty {
        for (row, o) in p.origin.iter().enumerate() {
            if o.is_none_or(|o| p.base.get(o) != p.lines.get(row)) {
                v.push(Mark { at: at(row), color: success() });
            }
        }
    }
    if mode == Mode::Hex
        && let Some(he) = &p.hex_edit
        && he.dirty
    {
        for row in 0..n {
            if hex_row_modified(&p.content.bytes, &he.bytes, row) {
                v.push(Mark { at: at(row), color: success() });
            }
        }
    }
    if let Kind::Diff(dv) = &rows.kind {
        let step = (dv.rows.len() / 2000).max(1);
        for (row, dr) in dv.rows.iter().enumerate() {
            let color = match dr.kind {
                DiffRowKind::Added { first, .. } if first || row % step == 0 => Some(diff_add_bar()),
                DiffRowKind::Removed { first, .. } if first || row % step == 0 => Some(diff_del_bar()),
                DiffRowKind::Folded { added, removed, .. } => Some(if added >= removed { diff_add_bar() } else { diff_del_bar() }),
                _ => None,
            };
            if let Some(color) = color {
                v.push(Mark { at: at(row), color });
            }
        }
    }
    if mode != Mode::Tree {
        let map_hit = |k: usize| match &rows.kind {
            Kind::Lines(_) => rows.row_of_line(k),
            _ => Some(k),
        };
        v.extend(p.hits.iter().filter_map(|&k| map_hit(k)).map(|r| Mark { at: at(r), color: warning() }));
        if let Some(r) = p.hits.get(p.hit).copied().and_then(map_hit) {
            v.push(Mark { at: at(r), color: accent() });
        }
    }
    let rc = Rc::new(v);
    *p.marks_cache.borrow_mut() = Some((key, rc.clone()));
    rc
}

pub fn view(this: &Browser, _window: &mut Window, cx: &mut Context<Browser>) -> AnyElement {
    let Some(p) = &this.preview else { return div().into_any_element() };
    let mode = this.mode;
    if mode == Mode::Edit
        && let Some(ed) = p.editor.clone()
    {
        return div()
            .size_full()
            .flex()
            .flex_col()
            .children(edit_bar(this, cx))
            .child(div().relative().flex_1().min_h_0().child(ed).child(crate::touch::no_pan_overlay()))
            .into_any_element();
    }
    // 单次构造 Rows 与软换行视觉映射，计算可见行数、最长行下标与缓存的滚动条刻度。
    let fallback_w = f32::from(this.preview_bounds.get().size.width);
    let rows_meta = Rows::new(p, mode);
    let vmap_meta = visual_map_of(p, mode, &rows_meta, true, fallback_w);
    let n = vmap_meta.as_ref().map_or_else(|| rows_meta.len(), |vm| vm.vrows.len());
    let single_wrapped = vmap_meta.is_some() && matches!(rows_meta.kind, Kind::Lines(_) | Kind::Diff(_));
    let widest = if single_wrapped { None } else { rows_meta.widest_row(p, mode) };
    let mark_list = marks_cached(mode, p, &rows_meta, vmap_meta.as_deref());
    let mut col = div().size_full().flex().flex_col();
    if mode == Mode::Edit
        && let Some(bar) = edit_bar(this, cx)
    {
        col = col.child(bar);
    }
    if mode == Mode::Hex
        && let Some(bar) = hex_bar(this, cx)
    {
        col = col.child(bar);
    }
    if let Some(h) = columns_header(this, cx) {
        col = col.child(h);
    }
    let mut list = crate::scrollbar::list_marked_rc(
        "text-rows",
        n,
        &p.scroll,
        mark_list,
        cx.processor(move |this, range: Range<usize>, _w, cx| {
            let mut out = Vec::new();
            let Some(p) = &this.preview else { return out };
            let rows = Rows::new(p, this.mode);
            let fw = f32::from(this.preview_bounds.get().size.width);
            let vmap = visual_map_of(p, this.mode, &rows, true, fw);
            let scroll_x = if vmap.is_some() && matches!(rows.kind, Kind::Lines(_) | Kind::Diff(_)) {
                0.0
            } else {
                (-f32::from(p.scroll.0.borrow().base_handle.offset().x)).max(0.0)
            };
            for vis_idx in range {
                out.push(row_el(this, p, &rows, vmap.as_deref(), vis_idx, scroll_x, cx));
            }
            out
        }),
    )
    .flex_1();
    if !single_wrapped {
        list = list.with_horizontal_sizing_behavior(ListHorizontalSizingBehavior::Unconstrained).with_width_from_item(widest);
    }
    let area = div()
        .id("text-area")
        .relative()
        .key_context("Preview")
        .track_focus(&p.focus)
        .flex_1()
        .min_h_0()
        .flex()
        .flex_col()
        .cursor(CursorStyle::IBeam)
        .on_action(cx.listener(|this, _: &SelectAll, _, cx| {
            select_all(this);
            cx.notify();
        }))
        .on_mouse_down(MouseButton::Left, cx.listener(mouse_down))
        .on_mouse_down(MouseButton::Right, cx.listener(right_click))
        .child(if n == 0 { div().p_3().child(small(tr!("空", "Empty"))).into_any_element() } else { list.into_any_element() })
        .child(crate::touch::no_pan_overlay());
    col.child(area).into_any_element()
}

#[cfg(test)]
mod tests {
    use super::{Pos, Sel, cell_span, changed_count, copy_text};

    fn p(row: usize, cell: usize, idx: usize) -> Pos {
        Pos { row, cell, idx }
    }

    #[test]
    fn copy_across_rows_and_cells() {
        let data = [vec!["ab", "cd", "ef"], vec!["gh", "ij", "kl"], vec!["mn", "op", "qr"]];
        let cells = |r: usize| data.get(r).map(|c| c.iter().map(|s| (*s).to_owned()).collect()).unwrap_or_default();
        // 反向跨行跨单元格选取（第 2 行第 0 列至第 0 行第 1 列中间）。
        let s = Sel { anchor: p(2, 0, 1), head: p(0, 1, 1) };
        assert_eq!(copy_text(&s, cells), "d\tef\r\ngh\tij\tkl\r\nm");
        // 单单元格内选取。
        let s = Sel { anchor: p(1, 1, 0), head: p(1, 1, 2) };
        assert_eq!(copy_text(&s, cells), "ij");
        assert!(Sel::at(p(1, 1, 1)).is_empty());
        assert_eq!(cell_span(&s, 1, 2, "kl"), None);
    }

    #[test]
    fn spans_respect_char_boundaries() {
        // “中” is 3 bytes; an index inside it falls back to its start.
        let s = Sel { anchor: p(0, 0, 1), head: p(0, 0, 5) };
        assert_eq!(cell_span(&s, 0, 0, "中文字"), Some(0..3));
        let s = Sel { anchor: p(0, 0, 0), head: p(0, 0, 99) };
        assert_eq!(cell_span(&s, 0, 0, "ab"), Some(0..2));
    }

    #[test]
    fn changed_lines() {
        let base: Vec<String> = ["a", "b", "c"].iter().map(|s| (*s).to_owned()).collect();
        let mut lines = base.clone();
        let mut origin: Vec<Option<usize>> = vec![Some(0), Some(1), Some(2)];
        assert_eq!(changed_count(&lines, &base, &origin), 0);
        "B".clone_into(&mut lines[1]);
        assert_eq!(changed_count(&lines, &base, &origin), 1);
        lines.insert(0, "new".into());
        origin.insert(0, None);
        assert_eq!(changed_count(&lines, &base, &origin), 2);
        lines.remove(3);
        origin.remove(3);
        assert_eq!(changed_count(&lines, &base, &origin), 3);
        assert_eq!(super::super::markup::line_kind("  ; note"), super::super::markup::LineKind::Comment);
        assert_eq!(super::super::markup::line_kind("#! tool note"), super::super::markup::LineKind::ToolComment);
        assert_eq!(super::super::markup::line_kind("#encoding cp932"), super::super::markup::LineKind::Directive);
        assert_eq!(super::super::markup::line_kind("a ; b"), super::super::markup::LineKind::Normal);
    }

    #[test]
    fn blank_area_double_click_is_not_on_text() {
        use super::{CHAR_W, click_on_text};
        assert!(!click_on_text(-4.0, 80.0));
        assert!(!click_on_text(0.0, 80.0));
        assert!(!click_on_text(10.0, 0.0));
        assert!(click_on_text(1.0, 80.0));
        assert!(click_on_text(80.0, 80.0));
        assert!(!click_on_text(80.0 + CHAR_W, 80.0));
    }

    #[test]
    fn diff_view_builds_and_folds_hunks() {
        use super::{DiffRowKind, build_diff_view};
        use std::collections::HashSet;

        let old: Vec<String> = ["a", "old1", "old2", "b", "c", "del", "d"].iter().map(|s| (*s).to_owned()).collect();
        let new: Vec<String> = ["a", "new1", "b", "c", "d"].iter().map(|s| (*s).to_owned()).collect();
        let diff = vnab_core::diff::diff_lines(&old, &new, "scn.xp3");
        assert_eq!(diff.hunks.len(), 2);

        // 全部展开：包含红块（Removed）和绿块（Added），每处 hunk 首行标记 first=true，且记录 new_at 供辅助线对齐。
        let open = build_diff_view(&new, &diff, &HashSet::new());
        assert_eq!(open.hunk_rows, vec![1, 6]);
        assert!(matches!(open.rows[1].kind, DiffRowKind::Removed { hunk: 0, first: true, old_no: 1, new_at: 1 }));
        assert!(matches!(open.rows[2].kind, DiffRowKind::Removed { hunk: 0, first: false, old_no: 2, new_at: 1 }));
        assert!(matches!(open.rows[3].kind, DiffRowKind::Added { hunk: 0, first: false, new_no: 1 }));
        assert!(matches!(open.rows[6].kind, DiffRowKind::Removed { hunk: 1, first: true, old_no: 5, new_at: 4 }));

        // 折叠第 0 处红绿块：该块收成 1 行 Folded，第 1 处块保持展开。
        let folded = build_diff_view(&new, &diff, &HashSet::from([0]));
        assert_eq!(folded.hunk_rows, vec![1, 4]);
        assert!(matches!(folded.rows[1].kind, DiffRowKind::Folded { hunk: 0, added: 1, removed: 2, new_start: 1 }));
        assert!(matches!(folded.rows[4].kind, DiffRowKind::Removed { hunk: 1, first: true, old_no: 5, new_at: 4 }));

        // 红绿块在结构化文本里保留连续缩进辅助线。
        let old_s: Vec<String> = ["{", "  hash: \"old\"", "  name: \"x\"", "}"].iter().map(|s| (*s).to_owned()).collect();
        let new_s: Vec<String> = ["{", "  hash: \"new\"", "  name: \"x\"", "}"].iter().map(|s| (*s).to_owned()).collect();
        let d_s = vnab_core::diff::diff_lines(&old_s, &new_s, "scn.xp3");
        let dv_s = build_diff_view(&new_s, &d_s, &HashSet::new());
        let st = crate::preview::structure::analyze(&new_s).unwrap();
        let removed_new_at = match dv_s.rows[1].kind {
            DiffRowKind::Removed { new_at, .. } => Some(new_at),
            _ => None,
        };
        assert_eq!(removed_new_at, Some(1));
        assert_eq!(st.guides_before(1), vec![(0, 0)]);
        assert_eq!(st.guides(1), vec![(0, 0)]);
    }

    #[test]
    fn live2d_dref_and_layered_modes() {
        use super::{Mode, body_modes};
        use std::sync::Arc;
        use vnab_core::browse::{Body, Content, Frame, Live2d, Merged};

        let mk = |body: Body, merged: Option<Box<Merged>>| Content {
            key: "k".into(),
            name: "n".into(),
            bytes: Arc::new(vec![1, 2, 3]),
            info: String::new(),
            notes: Vec::new(),
            body,
            edit: None,
            merged,
            diff: None,
            inspect: None,
        };
        let l2d = mk(Body::Live2d(Live2d { bytes: Arc::new(vec![1, 2, 3]), mosaic_tag: None, mosaic_cell: 8.0, premultiplied: false, export_dir: None }), None);
        let modes = body_modes(&l2d, false, false, &None);
        assert_eq!(modes.iter().map(|m| m.0).collect::<Vec<_>>(), [Mode::Read, Mode::Hex]);

        // `.dref`：主体为文本、merged 为合成图 → 阅读 / 修改 / 合成预览 / Hex。
        let dref = mk(
            Body::text(vec!["psb://a/b.png".into()], None),
            Some(Box::new(Merged {
                info: String::new(),
                notes: Vec::new(),
                body: Body::Image(vec![Frame { width: 1, height: 1, channels: 4, pixels: vec![0, 0, 0, 255], delay_ms: 0 }]),
            })),
        );
        let modes = body_modes(&dref, false, false, &None);
        assert_eq!(modes.iter().map(|m| m.0).collect::<Vec<_>>(), [Mode::Read, Mode::Edit, Mode::Compose, Mode::Hex]);

        // PE 可执行文件：PE 检测 / Hex。
        let pe = mk(Body::Info(vec![]), None);
        let modes = body_modes(&pe, false, true, &None);
        assert_eq!(modes.iter().map(|m| m.0).collect::<Vec<_>>(), [Mode::Read, Mode::Hex]);
    }

    #[test]
    fn strip_mtime_and_in_place_workplace_detection() {
        use super::{Source, edit_lines, join_work_copy, strip_mtime_suffix};
        use std::path::PathBuf;
        use std::sync::Arc;
        use vnab_core::browse::{Body, Content, Edit, Loc};

        assert_eq!(strip_mtime_suffix(r"D:\game\workplace\a.txt@17300012345"), r"D:\game\workplace\a.txt");
        assert_eq!(strip_mtime_suffix(r"D:\game\foo@bar.txt"), r"D:\game\foo@bar.txt");
        assert_eq!(strip_mtime_suffix(r"D:\game\plain.txt"), r"D:\game\plain.txt");

        let saved = PathBuf::from(r"D:\game\workplace\scr\wk\a.txt");
        let raw = "\u{feff}line1\nline2";
        let c = Content {
            key: format!("{}@173000999", saved.display()),
            name: "a.txt".into(),
            bytes: Arc::new(raw.as_bytes().to_vec()),
            info: String::new(),
            notes: Vec::new(),
            body: Body::text(vec!["line1".into(), "line2".into()], None),
            edit: Some(Edit { saved: saved.clone(), kind: "file".into(), game: None }),
            merged: None,
            diff: None,
            inspect: None,
        };
        let init = edit_lines(&c, Some(&Loc::Path(saved))).unwrap();
        assert!(matches!(init.source, Source::InPlace));
        assert!(init.has_bom);
        assert!(!init.trailing_nl);
        assert_eq!(init.breaks, vec!["\n".to_owned(), String::new()]);
        assert_eq!(init.lines, vec!["line1".to_owned(), "line2".to_owned()]);

        // 校验工作副本序列化对末尾换行与末尾空行的保留。
        assert_eq!(join_work_copy(&["a".into(), "b".into()], false, false), "a\r\nb");
        assert_eq!(join_work_copy(&["a".into(), "b".into()], true, false), "a\r\nb\r\n");
        assert_eq!(join_work_copy(&["a".into(), "b".into(), String::new()], true, false), "a\r\nb\r\n\r\n");
        assert_eq!(join_work_copy(&["a".into()], false, true), "\u{feff}a");
        assert_eq!(join_work_copy(&[], true, false), "");
    }

    #[test]
    fn parse_and_format_hex_bytes() {
        use super::{format_hex_bytes, parse_hex_bytes};

        assert_eq!(parse_hex_bytes("").unwrap(), Vec::<u8>::new());
        assert_eq!(parse_hex_bytes("   \t\r\n ").unwrap(), Vec::<u8>::new());
        assert_eq!(parse_hex_bytes("48 65 6c 6C\n6f\t21").unwrap(), b"Hello!".to_vec());
        assert_eq!(format_hex_bytes(&[0x00, 0x0A, 0xAB, 0xFF]), "00 0A AB FF");
        assert_eq!(parse_hex_bytes(&format_hex_bytes(&[0xDE, 0xAD, 0xBE, 0xEF])).unwrap(), vec![0xDE, 0xAD, 0xBE, 0xEF]);
        assert!(parse_hex_bytes("ABC").is_err(), "odd hex digits must fail");
        assert!(parse_hex_bytes("4G").is_err(), "non-hex ASCII must fail");
        assert!(parse_hex_bytes("48 中").is_err(), "non-ASCII must fail");
    }

    #[test]
    fn highlights_merge_selection_brackets_and_control_codes_without_overlap() {
        use super::{build_highlights, slice_range, slice_ranges};
        let text = "「ひゃあ%f源ノ角ゴシックB;#80ff88c0;♥%fuser;#;」";
        let ctrls = crate::preview::markup::control_spans(text);
        assert!(ctrls.len() >= 3, "expected control spans, got {ctrls:?}");
        // 部分重叠选区跨越控制符边界与括号，合并结果必须严格升序、互不重叠且留在文本长度内。
        let first_ctrl = &ctrls[0];
        let sel = Some(first_ctrl.start.saturating_sub(3)..(first_ctrl.end + 4).min(text.len()));
        let pair_span = 0..3;
        let hl = build_highlights(text.len(), sel, std::slice::from_ref(&pair_span), &ctrls, &[], false);
        assert!(!hl.is_empty());
        let mut prev_end = 0usize;
        for (r, style) in &hl {
            assert!(r.start < r.end && r.end <= text.len(), "bad range {r:?}");
            assert!(r.start >= prev_end, "overlapping or unsorted ranges: prev={prev_end}, cur={r:?}");
            assert!(style.color.is_some() || style.background_color.is_some());
            prev_end = r.end;
        }
        // 跨视觉软换行切片时，控制符与选区都能按切片边界精准截断并保持局部偏移。
        let mid = first_ctrl.start + 2;
        let left = slice_ranges(&ctrls, 0, mid);
        let right = slice_ranges(&ctrls, mid, text.len());
        assert_eq!(left.last().map(|r| r.end), Some(mid));
        assert_eq!(right.first().map(|r| r.start), Some(0));
        assert_eq!(slice_range(Some(2..10), 4, 8), Some(0..4));
        assert_eq!(slice_range(Some(0..3), 4, 8), None);
    }

    #[test]
    fn edit_lines_handles_binary_embedded_exe_target() {
        use std::sync::Arc;
        use vnab_core::browse::{Body, Content, Edit};

        let dir = std::env::temp_dir().join(format!("vnab-emb-edit-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let tmp = dir.join("game.exe");
        // 写入含非法 UTF-8 字节的二进制内容，模拟已输出的修改版 exe。
        std::fs::write(&tmp, [0x4D, 0x5A, 0x90, 0x00, 0xFF, 0xFE, 0x80]).unwrap();
        let content = Content {
            key: "embedded:game.exe|embedded.cf".to_owned(),
            name: "embedded.cf".to_owned(),
            bytes: Arc::new(b"steam=\"no\"\n".to_vec()),
            info: String::new(),
            notes: Vec::new(),
            body: Body::text(vec!["steam=\"no\"".to_owned()], None),
            edit: Some(Edit { saved: tmp.clone(), kind: "embedded:game.exe|embedded.cf".to_owned(), game: None }),
            merged: None,
            diff: None,
            inspect: None,
        };
        let init = super::edit_lines(&content, None).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(init.lines, vec!["steam=\"no\"".to_owned()]);
        assert_eq!(init.source, super::Source::WorkCopy(tmp));
        assert!(init.trailing_nl);
    }
}
