//! 底部控制台停靠栏：单行标题栏（展开切换、任务摘要、面包屑；展开时显示级别筛选、搜索与复制），
//! 展开后包含带进度条与停止按钮的任务区、日志列表及进程内命令行。
//! 日志包含 5 列：时间、级别圆点、分类、正文与数值。

use std::ops::Range;

use gpui::{prelude::*, *};
use vnab_core::log::{CAT_WIDTH, RowKind, more_text, note_text};
use vnab_core::task::Level;
use vnab_core::text::truncate;

use crate::app::{Browser, CopyTarget, Drag, ResizeDrag, TaskOutcome};
use crate::console_log::{ConsoleLog, Entry, LEVELS};
use crate::nav::{self, Crumb};
use crate::preview::{Pos, Sel, cell_span, copy_text};
use crate::settings::{CONSOLE_MAX, CONSOLE_MIN};
use crate::theme::*;

/// 日志级别圆点颜色（四色语义仅在此处生效）。
fn color(level: Level) -> u32 {
    match level {
        Level::Plain | Level::Heading => tertiary(),
        Level::Info => accent_text(),
        Level::Ok => success(),
        Level::Warn => warning(),
        Level::Error => danger(),
    }
}

fn level_name(level: Level) -> &'static str {
    match level {
        Level::Info => tr!("信息", "Info"),
        Level::Ok => tr!("完成", "Done"),
        Level::Warn => tr!("警告", "Warnings"),
        Level::Error => tr!("错误", "Errors"),
        Level::Plain | Level::Heading => "",
    }
}

/// 12 px 等宽字体下单列宽度的估算值（用于日志表格对齐）。
const MONO_UNIT: f32 = 7.2;
const ROW_H: f32 = 18.;
const PAD_LEFT: f32 = 4.;
const TIME_W: f32 = 54.;
const DOT_W: f32 = 8.;
const CAT_W: f32 = 60.;
const COL_GAP: f32 = 6.;
const INDENT_W: f32 = 14.;
const FOLD_BTN_W: f32 = 16.;
const COPY_BTN_W: f32 = 22.;
const VAL_GAP: f32 = 10.;
const PAIR_GAP: f32 = MONO_UNIT * 2.;

// ---------------------------------------------------------------------- 命令行

/// 解析后的控制台命令。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    /// `clear` / `cls`：清空日志与已结束任务。
    Clear,
    /// `help` / `-h`：输出通用帮助。
    Help,
    /// `identify [DIR]`：识别指定或当前目录的游戏引擎。
    Identify(String),
    /// `pe <file>`：静态 PE 头与加壳/保护检测。
    Pe(Vec<String>),
    /// `unpack <exe> [-o <out>] [--info]`：静态 EXE 脱壳。
    Unpack(Vec<String>),
    /// 引擎子命令：引擎 ID 及参数（缺少时自动补 `-g <game>`）。
    Run { engine: String, args: Vec<String> },
    /// 未指定引擎 ID 的 `-g DIR …`：先识别目录，再用对应引擎执行。
    Detect { args: Vec<String> },
}

/// 判断 `token` 是否为程序名（`vnab`、`vnab.exe` 或指向它们的路径）。
fn is_program(token: &str) -> bool {
    let base = token.rsplit(['\\', '/']).next().unwrap_or(token).to_ascii_lowercase();
    base == "vnab" || base == "vnab.exe"
}

/// 按 `vnab …` 语法解析一行控制台输入：自动剥离前导程序名；
/// 若命令未显式传入 `-g`，则用当前游戏 `game`（引擎 ID、根目录）补齐。
pub fn parse_command(line: &str, game: Option<(&str, &str)>, is_engine: impl Fn(&str) -> bool) -> Result<Option<Command>, String> {
    let mut args = vnab_cli::split_args(line.trim());
    if args.first().is_some_and(|a| is_program(a)) {
        args.remove(0);
    }
    let Some(first) = args.first().cloned() else { return Ok(None) };
    let has_game = args.iter().any(|a| a == "-g" || a == "--game");
    let with_game = |engine: &str, rest: Vec<String>| -> Vec<String> {
        match game {
            Some((id, root)) if !has_game && id == engine => ["-g".to_owned(), root.to_owned()].into_iter().chain(rest).collect(),
            _ => rest,
        }
    };
    Ok(Some(match first.to_ascii_lowercase().as_str() {
        "clear" | "cls" => Command::Clear,
        "help" | "-h" | "--help" | "?" => Command::Help,
        "identify" => Command::Identify(args.get(1).cloned().or_else(|| game.map(|g| g.1.to_owned())).unwrap_or_else(|| ".".into())),
        "pe" => Command::Pe(args.get(1..).unwrap_or_default().to_vec()),
        "unpack" => Command::Unpack(args.get(1..).unwrap_or_default().to_vec()),
        _ if is_engine(&first) => {
            let rest = args.get(1..).unwrap_or_default().to_vec();
            Command::Run { args: with_game(&first, rest), engine: first }
        }
        _ if has_game => Command::Detect { args },
        _ => match game {
            Some((id, _)) => Command::Run { engine: id.to_owned(), args: with_game(id, args) },
            None => {
                return Err(tr!("先打开一个游戏，或写出引擎（如 params -g <游戏目录> …）", "Open a game first, or name the engine (e.g. params -g <game> …)")
                    .to_owned());
            }
        },
    }))
}

// ---------------------------------------------------------------------- 视图渲染

/// 面包屑路径分段：`(显示标签, 跳转列深度)`，`None` 表示末级文件。
fn segments(this: &Browser) -> Vec<(String, Option<usize>)> {
    let mut v = vec![("⌂".to_owned(), Some(0))];
    for (d, c) in this.columns.iter().enumerate().skip(1) {
        v.push((c.title.clone(), Some(d)));
    }
    if let Some(p) = &this.preview {
        v.push((p.content.name.rsplit(['\\', '/']).next().unwrap_or(&p.content.name).to_owned(), None));
    }
    v
}

fn crumb_el(id: impl Into<ElementId>, label: String, full: String, depth: Option<usize>, cx: &mut Context<Browser>) -> Stateful<Div> {
    let mut el = div()
        .id(id)
        .px(px(6.))
        .h(px(20.))
        .flex()
        .items_center()
        .rounded(px(4.))
        .whitespace_nowrap()
        .text_size(px(11.5))
        .text_color(rgb(secondary()))
        .child(vnab_core::text::truncate(&label, 24))
        .tooltip(move |_, cx| tip(full.clone(), cx));
    if let Some(d) = depth {
        el = el.cursor_pointer().hover(|s| s.bg(rgba(hover())).text_color(rgb(text()))).on_click(cx.listener(move |this, _, _, cx| this.go_to_depth(d, cx)));
    }
    el
}

fn breadcrumbs(this: &Browser, cx: &mut Context<Browser>) -> Div {
    let segs = segments(this);
    let mut row = div().flex().items_center().min_w_0().overflow_hidden();
    for (i, slot) in nav::crumbs(segs.len(), 6).into_iter().enumerate() {
        if i > 0 {
            row = row.child(div().text_size(px(11.)).text_color(rgb(tertiary())).child("›"));
        }
        match slot {
            Crumb::Seg(k) => {
                if let Some((label, depth)) = segs.get(k).cloned() {
                    row = row.child(crumb_el(("crumb", k), label.clone(), label, depth, cx));
                }
            }
            Crumb::More(hidden) => {
                let names: Vec<String> = hidden.iter().filter_map(|&k| segs.get(k).map(|s| s.0.clone())).collect();
                let last = hidden.last().and_then(|&k| segs.get(k)).and_then(|s| s.1);
                row = row.child(crumb_el("crumb-more", "…".into(), names.join(" › "), last, cx));
            }
        }
    }
    row
}

fn header(this: &Browser, cx: &mut Context<Browser>) -> Div {
    let open = this.settings.console;
    let total = this.console.tasks.len();
    let running = this.console.tasks.iter().filter(|t| t.ended.is_none()).count();
    let summary = match (total, running) {
        (0, _) => tr!("没有任务", "No tasks").to_owned(),
        (t, 0) => vnab_core::log::items(t, "个任务", "tasks"),
        (t, r) => trf!("{} / {r} 个运行中", "{} / {r} running", vnab_core::log::items(t, "个任务", "tasks")),
    };
    let has_log = !this.console.log.is_empty();
    let mut row = div()
        .h(px(30.))
        .flex_none()
        .flex()
        .items_center()
        .gap_2()
        .px(px(8.))
        .child(
            div()
                .id("console-toggle")
                .flex()
                .items_center()
                .gap_1()
                .px(px(6.))
                .h(px(22.))
                .rounded(px(4.))
                .cursor_pointer()
                .hover(|s| s.bg(rgba(hover())))
                .child(div().text_size(px(10.)).text_color(rgb(secondary())).child(if open { "▾" } else { "▸" }))
                .child(caption(tr!("控制台", "Console")))
                .on_click(cx.listener(|this, _, _, cx| this.toggle_console(cx))),
        )
        .child(div().text_size(px(11.5)).text_color(rgb(if running > 0 { accent_text() } else { tertiary() })).whitespace_nowrap().child(summary))
        .child(div().w(px(1.)).h(px(14.)).bg(rgb(border())))
        .child(div().flex_1().min_w_0().child(breadcrumbs(this, cx)));
    if open {
        for level in LEVELS {
            row = row.child(level_chip(this, level, cx));
        }
        let has_sel = this.console.sel.is_some_and(|s| !s.is_empty());
        row = row.child(div().w(px(180.)).child(this.log_search.clone())).child(
            button("log-copy", if has_sel { tr!("复制选中", "Copy selection") } else { tr!("复制全部", "Copy all") }, false, has_log).on_click(cx.listener(
                |this, _, _, cx| {
                    let has_sel = this.console.sel.is_some_and(|s| !s.is_empty());
                    let text = this.console_text(has_sel);
                    cx.write_to_clipboard(ClipboardItem::new_string(text));
                },
            )),
        );
    }
    row
}

/// 带计数的日志级别筛选标签；警告与错误仅在计数非零时着色。
fn level_chip(this: &Browser, level: Level, cx: &mut Context<Browser>) -> Stateful<Div> {
    let n = this.console.log.count(level);
    let hidden = LEVELS.iter().position(|l| *l == level).is_some_and(|i| this.console.log.hidden[i]);
    let lit = n > 0;
    let dot_color = if matches!(level, Level::Warn | Level::Error) && n == 0 { tertiary() } else { color(level) };
    div()
        .id(("log-level", level as usize))
        .h(px(22.))
        .px(px(7.))
        .flex()
        .items_center()
        .gap_1()
        .rounded(px(4.))
        .cursor_pointer()
        .text_size(px(11.5))
        .whitespace_nowrap()
        .text_color(rgb(if hidden {
            tertiary()
        } else if lit {
            text()
        } else {
            secondary()
        }))
        .when(!hidden, |s| s.bg(rgb(control())))
        .hover(|s| s.bg(rgb(control_hover())))
        .child(div().size(px(7.)).rounded(px(4.)).bg(rgb(if hidden { tertiary() } else { dot_color })))
        .child(format!("{} {}", level_name(level), vnab_core::log::count(n)))
        .tooltip(move |_, cx| {
            tip(if hidden { tr!("单击显示该级别", "Click to show this level") } else { tr!("单击隐藏该级别", "Click to hide this level") }, cx)
        })
        .on_click(cx.listener(move |this, _, _, cx| {
            this.console.log.toggle_level(level);
            this.console_changed();
            cx.notify();
        }))
}

/// 不确定进度条滑块起点（占轨道比例）：滑块宽 [`SWEEP_W`]，每 [`SWEEP_MS`] 毫秒往返扫过一次。
const SWEEP_W: f32 = 0.3;
const SWEEP_MS: f32 = 1400.;

#[must_use]
pub fn sweep_at(elapsed_ms: f32) -> f32 {
    let phase = (elapsed_ms % SWEEP_MS) / SWEEP_MS;
    -SWEEP_W + (1. + SWEEP_W) * phase
}

/// 高度为 `h` 的进度条：有 `frac` 时按比例填充，为 `None`（总数未知）时显示往返扫动滑块。
pub fn progress_bar(frac: Option<f32>, since: std::time::Instant, h: f32) -> Div {
    let track = div().relative().overflow_hidden().h(px(h)).rounded(px(h / 2.)).bg(rgb(control()));
    match frac {
        Some(f) => track.child(div().h_full().rounded(px(h / 2.)).bg(rgb(accent())).w(relative(f.clamp(0., 1.)))),
        None => {
            let at = sweep_at(since.elapsed().as_secs_f32() * 1000.);
            track.child(div().absolute().top_0().h_full().rounded(px(h / 2.)).bg(rgb(accent())).left(relative(at)).w(relative(SWEEP_W)))
        }
    }
}

/// 任务区一行的高度（有“停止”按钮的行和没有的一样高，任务区的高度才算得准）。
const TASK_ROW: f32 = 26.;
const TASK_GAP: f32 = 4.;
/// 任务区最多露出几行，多了自己滚动。
pub const TASK_ROWS_MAX: usize = 4;

/// 已完成的任务收起着没有：用户点过就照点的，没点过时任务多（超过 [`TASK_ROWS_MAX`]）就收起。
#[must_use]
pub fn done_folded(choice: Option<bool>, total: usize) -> bool {
    choice.unwrap_or(total > TASK_ROWS_MAX)
}

/// 任务区高度：按 `rows` 计算，最多展示 [`TASK_ROWS_MAX`] 行，避免被下方日志区压缩遮挡。
#[must_use]
pub fn tasks_height(rows: usize) -> f32 {
    let n = rows.min(TASK_ROWS_MAX);
    if n == 0 { 0. } else { n as f32 * TASK_ROW + (n - 1) as f32 * TASK_GAP }
}

fn tasks(this: &Browser, cx: &mut Context<Browser>) -> Option<crate::scrollbar::ScrollArea> {
    let total = this.console.tasks.len();
    if total == 0 {
        return None;
    }
    let done = this.console.tasks.iter().filter(|t| t.ended.is_some()).count();
    let folded = done_folded(this.console.done_folded, total);
    let mut rows = 0;
    let mut list =
        crate::scrollbar::area_with("console-tasks", &this.console.tasks_scroll).flex().flex_col().gap(px(TASK_GAP)).pr(px(crate::scrollbar::GUTTER));
    if done > 0 {
        rows += 1;
        list = list.child(
            div()
                .flex_none()
                .h(px(TASK_ROW))
                .flex()
                .items_center()
                .gap_2()
                .text_size(px(12.))
                .child(
                    div()
                        .id("tasks-fold")
                        .px(px(6.))
                        .rounded(px(4.))
                        .cursor_pointer()
                        .text_color(rgb(secondary()))
                        .hover(|s| s.bg(rgba(hover())))
                        .child(format!("{} {}", if folded { "▸" } else { "▾" }, trf!("已完成 {done} 个", "{done} finished")))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.console.done_folded = Some(!folded);
                            cx.notify();
                        })),
                )
                .child(div().flex_1())
                .child(button("tasks-clear", tr!("清除已完成", "Clear finished"), false, true).on_click(cx.listener(|this, _, _, cx| {
                    this.clear_finished();
                    cx.notify();
                }))),
        );
    }
    for t in this.console.tasks.iter().rev().filter(|t| !(folded && t.ended.is_some())) {
        rows += 1;
        let id = t.id;
        let p = t.task.snapshot();
        let status = match &t.ended {
            Some((outcome, secs)) => {
                let (ok, text) = match outcome {
                    TaskOutcome::Done => (true, tr!("完成", "Done").to_owned()),
                    TaskOutcome::Stopped => (false, tr!("已停止", "Stopped").to_owned()),
                    TaskOutcome::Cancelled => (false, tr!("已取消", "Cancelled").to_owned()),
                    TaskOutcome::Failed(e) => (false, e.clone()),
                };
                div()
                    .flex()
                    .gap_2()
                    .child(div().flex_1().min_w_0().truncate().text_color(rgb(if ok { success() } else { warning() })).child(text))
                    .child(div().flex_none().text_color(rgb(tertiary())).child(vnab_core::log::secs(*secs)))
                    .into_any_element()
            }
            None => {
                // 阶段、计数、细节：读封包索引 3 / 10 · evimage.xp3；什么都还没报的写“运行中…”。
                let text = p.text();
                let full = text.clone();
                div()
                    .id(("task-progress", id))
                    .text_color(rgb(secondary()))
                    .truncate()
                    .child(if text.is_empty() { tr!("运行中…", "Running…").to_owned() } else { text })
                    .tooltip(move |_, cx| tip(full.clone(), cx))
                    .into_any_element()
            }
        };
        let bar = if t.ended.is_some() { progress_bar(Some(1.), t.started, 6.) } else { progress_bar(p.fraction(), t.started, 6.) };
        let mut row = div()
            .flex_none()
            .h(px(TASK_ROW))
            .flex()
            .items_center()
            .gap_2()
            .text_size(px(12.))
            .child(div().w(px(260.)).flex_none().overflow_hidden().whitespace_nowrap().child(truncate(&t.title, 42)))
            .child(bar.w(px(140.)).flex_none())
            .child(div().flex_1().min_w_0().overflow_hidden().whitespace_nowrap().child(status));
        if t.ended.is_none() {
            let stopping = t.task.is_cancelled();
            row = row.child(button(("stop", id), if stopping { tr!("正在停止…", "Stopping…") } else { tr!("停止", "Stop") }, false, !stopping).on_click(
                cx.listener(move |this, _, _, cx| {
                    this.stop_task(id);
                    cx.notify();
                }),
            ));
        }
        list = list.child(row);
    }
    Some(list.flex_none().h(px(tasks_height(rows))))
}
// ---------------------------------------------------------------------- 日志字符选取与渲染

/// 控制台日志一行中的单个可选中文本段（渲染与命中测试严格共用同一组偏移常量，保证拖选蓝底与光标逐像素对齐）。
#[derive(Debug, Clone)]
struct Seg {
    text: String,
    fixed_w: Option<f32>,
    mono: bool,
    bold: bool,
    right_align: bool,
    font_size: f32,
    /// 从上一段右缘（第 0 段从行左缘 `0.0`）到本段左缘的非文本间距（边距、圆点、缩进、按钮等）。
    lead_gap: f32,
}

fn cat_label(e: &Entry) -> String {
    if e.row.depth != 0 {
        return String::new();
    }
    e.line().map(|l| truncate(vnab_core::log::Cat::relabel(&l.cat).unwrap_or(&l.cat), CAT_WIDTH)).unwrap_or_default()
}

fn row_segments(e: &Entry) -> Vec<Seg> {
    let mut out = Vec::new();
    let top = e.row.depth == 0;
    let mut gap = PAD_LEFT;
    if top && !e.time.is_empty() {
        out.push(Seg { text: e.time.clone(), fixed_w: Some(TIME_W), mono: false, bold: false, right_align: false, font_size: 11., lead_gap: gap });
        gap = COL_GAP + DOT_W + COL_GAP;
    } else {
        gap += TIME_W + COL_GAP + DOT_W + COL_GAP;
    }
    let cat = cat_label(e);
    if !cat.is_empty() {
        out.push(Seg { text: cat, fixed_w: Some(CAT_W), mono: false, bold: false, right_align: false, font_size: 12., lead_gap: gap });
        gap = COL_GAP;
    } else {
        gap += CAT_W + COL_GAP;
    }
    gap += f32::from(e.row.depth) * INDENT_W;
    match &e.row.kind {
        RowKind::Line { line, head } => {
            if *head {
                gap += FOLD_BTN_W;
            }
            out.push(Seg {
                text: line.text.clone(),
                fixed_w: None,
                mono: false,
                bold: line.level == Level::Heading || line.total,
                right_align: false,
                font_size: 12.,
                lead_gap: gap,
            });
            let mut val_gap = 0.;
            if !line.full.is_empty() {
                val_gap += COPY_BTN_W;
            }
            if !line.value.is_empty() {
                out.push(Seg {
                    text: truncate(&line.value, 32),
                    fixed_w: None,
                    mono: false,
                    bold: false,
                    right_align: false,
                    font_size: 12.,
                    lead_gap: val_gap + VAL_GAP,
                });
            }
        }
        RowKind::Title(t) => {
            out.push(Seg { text: t.clone(), fixed_w: None, mono: false, bold: true, right_align: false, font_size: 12., lead_gap: gap });
        }
        RowKind::Columns(c) | RowKind::Cells(c) => {
            for (idx, (txt, right)) in c.iter().enumerate() {
                let w = e.row.widths.get(idx).copied().unwrap_or(0) as f32 * MONO_UNIT + 4.;
                out.push(Seg {
                    text: txt.clone(),
                    fixed_w: Some(w),
                    mono: true,
                    bold: false,
                    right_align: *right,
                    font_size: 12.,
                    lead_gap: if idx == 0 { gap } else { PAIR_GAP },
                });
            }
        }
        RowKind::Pair(p) => {
            let kw = e.row.widths.first().copied().unwrap_or(0) as f32 * MONO_UNIT + 4.;
            out.push(Seg { text: p.key.clone(), fixed_w: Some(kw), mono: false, bold: false, right_align: false, font_size: 12., lead_gap: gap });
            out.push(Seg { text: p.value.clone(), fixed_w: None, mono: false, bold: false, right_align: false, font_size: 12., lead_gap: PAIR_GAP });
            if !p.note.is_empty() {
                out.push(Seg { text: note_text(&p.note), fixed_w: None, mono: false, bold: false, right_align: false, font_size: 12., lead_gap: PAIR_GAP });
            }
        }
        RowKind::More { n, report } => {
            out.push(Seg { text: more_text(*n, report), fixed_w: None, mono: false, bold: false, right_align: false, font_size: 12., lead_gap: gap });
        }
    }
    out
}

fn row_cells(e: &Entry) -> Vec<String> {
    row_segments(e).into_iter().map(|s| s.text).collect()
}

/// 按字符级选区导出控制台选中文本（跨段用制表符连接，跨行用 CRLF 连接）。
#[must_use]
pub fn selection_text(log: &ConsoleLog, sel: Sel) -> String {
    copy_text(&sel, |r| log.shown(r).map(row_cells).unwrap_or_default())
}

/// 选中当前控制台可见的全部日志文本。
pub fn select_all(this: &mut Browser) {
    let n = this.console.log.len();
    if n == 0 {
        return;
    }
    let last = n - 1;
    let cells = this.console.log.shown(last).map(row_cells).unwrap_or_default();
    let c = cells.len().saturating_sub(1);
    let end = cells.get(c).map_or(0, String::len);
    this.console.sel = Some(Sel { anchor: Pos::default(), head: Pos { row: last, cell: c, idx: end } });
    this.copy_target = CopyTarget::Console;
}

fn shape_seg(seg: &Seg, window: &Window) -> Option<crate::preview::tabs::ExpandedShaped> {
    if seg.text.is_empty() {
        return None;
    }
    let exp = crate::preview::tabs::ExpandedLine::new(&seg.text);
    let mut f = font(if seg.mono { MONO_FONT } else { UI_FONT });
    if seg.bold {
        f.weight = FontWeight::SEMIBOLD;
    }
    let run = TextRun { len: exp.text.len(), font: f, color: black(), background_color: None, underline: None, strikethrough: None };
    let shaped = window.text_system().shape_line(exp.text.clone(), px(seg.font_size), &[run], None);
    Some(crate::preview::tabs::ExpandedShaped { shaped, exp })
}

fn hit_detail(this: &Browser, pos: Point<Pixels>, window: &Window) -> Option<(Pos, bool)> {
    let n = this.console.log.len();
    if n == 0 {
        return None;
    }
    let (b, off) = {
        let st = this.console.scroll.0.borrow();
        (st.base_handle.bounds(), st.base_handle.offset())
    };
    let y = f32::from(pos.y - b.top() - off.y);
    let x = f32::from(pos.x - b.left() - off.x);
    if y < 0. {
        return Some((Pos::default(), false));
    }
    let row = (y / ROW_H).floor() as usize;
    if row >= n {
        let last = n - 1;
        let cells = this.console.log.shown(last).map(row_cells).unwrap_or_default();
        let c = cells.len().saturating_sub(1);
        return Some((Pos { row: last, cell: c, idx: cells.get(c).map_or(0, String::len) }, false));
    }
    let e = this.console.log.shown(row)?;
    let segs = row_segments(e);
    if segs.is_empty() {
        return Some((Pos { row, cell: 0, idx: 0 }, false));
    }
    // 顺序测量每段精确横坐标（与 row_el 布局完全同源）。
    let mut cur_x = 0.0f32;
    let mut boxes: Vec<(f32, f32, f32, Option<crate::preview::tabs::ExpandedShaped>)> = Vec::with_capacity(segs.len());
    for seg in &segs {
        let seg_left = cur_x + seg.lead_gap;
        let shaped = shape_seg(seg, window);
        let shaped_w = shaped.as_ref().map_or(0.0, |s| f32::from(s.width()));
        let box_w = seg.fixed_w.unwrap_or(shaped_w);
        let text_left = if seg.right_align { seg_left + (box_w - shaped_w).max(0.0) } else { seg_left };
        boxes.push((seg_left, seg_left + box_w, text_left, shaped));
        cur_x = seg_left + box_w;
    }
    let c = boxes.iter().rposition(|&(l, _, _, _)| l <= x).unwrap_or(0);
    let seg = &segs[c];
    let (_, _, text_left, shaped) = &boxes[c];
    let local = x - *text_left;
    let (idx, on_text) = if local <= 0.0 {
        (0, false)
    } else if let Some(sh) = shaped {
        let i = sh.raw_for_x(px(local));
        (seg.text.floor_char_boundary(i), local <= f32::from(sh.width()) + 4.0)
    } else {
        (0, false)
    };
    Some((Pos { row, cell: c, idx }, on_text))
}

fn log_mouse_down(this: &mut Browser, ev: &MouseDownEvent, window: &mut Window, cx: &mut Context<Browser>) {
    cx.stop_propagation();
    this.copy_target = CopyTarget::Console;
    if let Some(p) = &this.preview {
        p.props.clear_selection();
    }
    if this.has_popups() {
        this.close_all_popups();
    }
    window.focus(&this.focus);
    let Some((pos, on_text)) = hit_detail(this, ev.position, window) else { return };
    if ev.click_count >= 3 {
        if on_text && let Some(e) = this.console.log.shown(pos.row) {
            let cells = row_cells(e);
            let last_c = cells.len().saturating_sub(1);
            let end = cells.get(last_c).map_or(0, String::len);
            this.console.sel = Some(Sel { anchor: Pos { row: pos.row, cell: 0, idx: 0 }, head: Pos { row: pos.row, cell: last_c, idx: end } });
        } else {
            this.console.sel = Some(Sel::at(pos));
        }
        this.drag = None;
        cx.notify();
        return;
    }
    if ev.click_count == 2 {
        if on_text && let Some(e) = this.console.log.shown(pos.row) {
            let cells = row_cells(e);
            if let Some(txt) = cells.get(pos.cell) {
                let r = crate::input::word_range_at(txt, pos.idx);
                this.console.sel =
                    Some(Sel { anchor: Pos { row: pos.row, cell: pos.cell, idx: r.start }, head: Pos { row: pos.row, cell: pos.cell, idx: r.end } });
            }
        } else {
            this.console.sel = Some(Sel::at(pos));
        }
        this.drag = None;
        cx.notify();
        return;
    }
    match (ev.modifiers.shift, &mut this.console.sel) {
        (true, Some(s)) => s.head = pos,
        _ => this.console.sel = Some(Sel::at(pos)),
    }
    this.drag = Some(Drag::LogSelect { down: ev.position, moved: false, last: ev.position });
    cx.notify();
}

fn log_drag_move(this: &mut Browser, pos: Point<Pixels>, window: &Window, cx: &mut Context<Browser>) {
    let Some(Drag::LogSelect { down, moved, .. }) = this.drag else { return };
    let moved = moved || (f32::from(pos.x - down.x)).abs() + (f32::from(pos.y - down.y)).abs() > 3.0;
    this.drag = Some(Drag::LogSelect { down, moved, last: pos });
    if moved
        && let Some((h, _)) = hit_detail(this, pos, window)
        && let Some(s) = &mut this.console.sel
    {
        s.head = h;
    }
    cx.notify();
}

/// 拖选超出控制台日志上下边界时自动平滑滚动并扩展选区。
pub fn autoscroll(this: &mut Browser) -> bool {
    let Some(Drag::LogSelect { last, moved: true, .. }) = this.drag else { return false };
    let (handle, b) = {
        let st = this.console.scroll.0.borrow();
        (st.base_handle.clone(), st.base_handle.bounds())
    };
    let (top, bottom) = (f32::from(b.top()), f32::from(b.bottom()));
    let y = f32::from(last.y);
    let dy = if y < top {
        ((top - y) / 18.0).clamp(1.0, 4.0) * ROW_H
    } else if y > bottom {
        -((y - bottom) / 18.0).clamp(1.0, 4.0) * ROW_H
    } else {
        return false;
    };
    let off = handle.offset();
    let max = f32::from(handle.max_offset().height);
    let ny = (f32::from(off.y) + dy).clamp(-max, 0.0);
    handle.set_offset(point(off.x, px(ny)));
    let n = this.console.log.len();
    if n == 0 {
        return true;
    }
    let head = if dy > 0.0 {
        let r = ((-ny) / ROW_H).floor().max(0.0) as usize;
        Pos { row: r.min(n - 1), cell: 0, idx: 0 }
    } else {
        let r = (((-ny) + f32::from(b.size.height)) / ROW_H).floor() as usize;
        let r = r.min(n - 1);
        let cells = this.console.log.shown(r).map(row_cells).unwrap_or_default();
        let c = cells.len().saturating_sub(1);
        Pos { row: r, cell: c, idx: cells.get(c).map_or(0, String::len) }
    };
    if let Some(s) = &mut this.console.sel {
        s.head = head;
    }
    true
}

fn log_drag_tracker(cx: &mut Context<Browser>) -> impl IntoElement {
    let weak = cx.entity().downgrade();
    canvas(
        |_, _, _| {},
        move |_, (), window, _| {
            let w = weak.clone();
            window.on_mouse_event(move |ev: &MouseMoveEvent, phase, window, cx| {
                if phase == DispatchPhase::Capture {
                    let _ = w.update(cx, |this, cx| {
                        if matches!(this.drag, Some(Drag::LogSelect { .. })) {
                            if ev.pressed_button == Some(MouseButton::Left) {
                                log_drag_move(this, ev.position, window, cx);
                            } else {
                                this.drag = None;
                                cx.notify();
                            }
                        }
                    });
                }
            });
            let w = weak.clone();
            window.on_mouse_event(move |ev: &MouseUpEvent, phase, _, cx| {
                if phase == DispatchPhase::Capture && ev.button == MouseButton::Left {
                    let _ = w.update(cx, |this, cx| {
                        if matches!(this.drag, Some(Drag::LogSelect { .. })) {
                            this.drag = None;
                            cx.notify();
                        }
                    });
                }
            });
        },
    )
    .absolute()
    .size_0()
}

fn styled_seg(text: String, span: Option<Range<usize>>) -> StyledText {
    let exp = crate::preview::tabs::ExpandedLine::from_owned(text);
    let mapped = span.filter(|r| !r.is_empty()).map(|r| exp.map_range(r)).filter(|r| !r.is_empty());
    let t = StyledText::new(exp.text);
    match mapped {
        Some(r) => t.with_highlights([(r, HighlightStyle { background_color: Some(rgba(text_sel()).into()), ..Default::default() })]),
        None => t,
    }
}

fn row_el(this: &Browser, row_idx: usize, e: &Entry, cx: &mut Context<Browser>) -> Stateful<Div> {
    let line = e.line();
    let level = line.map_or(Level::Plain, |l| l.level);
    let grey = line.is_some_and(|l| l.level == Level::Heading || l.total);
    let top = e.row.depth == 0;
    let sel = this.console.sel.filter(|s| !s.is_empty());
    let mut cell_idx = 0usize;
    let mut next_seg = |txt: String| -> StyledText {
        let sp = sel.as_ref().and_then(|s| cell_span(s, row_idx, cell_idx, &txt));
        cell_idx += 1;
        styled_seg(txt, sp)
    };
    let dot = div()
        .w(px(DOT_W))
        .mr(px(COL_GAP))
        .flex_none()
        .flex()
        .justify_center()
        .when(top && matches!(level, Level::Info | Level::Ok | Level::Warn | Level::Error), |s| {
            s.child(div().size(px(7.)).rounded(px(4.)).bg(rgb(color(level))))
        });
    let time_box = {
        let base = div().w(px(TIME_W)).mr(px(COL_GAP)).flex_none().text_size(px(11.)).text_color(rgb(tertiary()));
        if top && !e.time.is_empty() { base.child(next_seg(e.time.clone())) } else { base }
    };
    let cat = cat_label(e);
    let cat_box = {
        let base = div().w(px(CAT_W)).mr(px(COL_GAP)).flex_none().overflow_hidden().text_color(rgb(secondary()));
        if !cat.is_empty() { base.child(next_seg(cat)) } else { base }
    };
    let indent = f32::from(e.row.depth) * INDENT_W;
    let open = this.console.log.is_open(e.id);
    let mut row = div()
        .id(("log-row", row_idx))
        .h(px(ROW_H))
        .flex()
        .items_center()
        .pl(px(PAD_LEFT))
        .pr(px(crate::scrollbar::GUTTER + 4.))
        .whitespace_nowrap()
        .text_size(px(12.))
        .when(grey, |s| s.bg(rgba(hover())))
        .child(time_box)
        .child(dot)
        .child(cat_box);
    if indent > 0.0 {
        row = row.child(div().w(px(indent)).flex_none());
    }
    match &e.row.kind {
        RowKind::Line { line, head } => {
            if *head {
                let id = e.id;
                row = row.child(
                    div()
                        .id(("log-fold", id))
                        .w(px(12.))
                        .mr(px(4.))
                        .flex_none()
                        .text_size(px(10.))
                        .text_color(rgb(secondary()))
                        .cursor_pointer()
                        .child(if open { "▾" } else { "▸" })
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.console.log.toggle_group(id);
                            this.console_changed();
                            cx.notify();
                        })),
                );
            }
            let full = if line.full.is_empty() { line.text.clone() } else { format!("{}\n{}", line.text, line.full) };
            let fg = if line.level == Level::Plain { secondary() } else { text() };
            row = row.child(
                div()
                    .id(("log-text", e.id))
                    .flex_none()
                    .whitespace_nowrap()
                    .text_color(rgb(fg))
                    .when(line.level == Level::Heading || line.total, |s| s.font_weight(FontWeight::SEMIBOLD))
                    .child(next_seg(line.text.clone()))
                    .tooltip(move |_, cx| tip(full.clone(), cx)),
            );
            if !line.full.is_empty() {
                let copy = line.full.clone();
                row = row.child(
                    div()
                        .id(("log-copy-full", e.id))
                        .flex_none()
                        .ml(px(4.))
                        .w(px(18.))
                        .flex()
                        .justify_center()
                        .rounded(px(3.))
                        .cursor_pointer()
                        .text_color(rgb(tertiary()))
                        .hover(|s| s.bg(rgba(hover())).text_color(rgb(text())))
                        .child("⧉")
                        .tooltip(|_, cx| tip(tr!("复制完整的路径 / 哈希", "Copy the full path / hash"), cx))
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_click(move |_, _, cx| cx.write_to_clipboard(ClipboardItem::new_string(copy.clone()))),
                );
            }
            if !line.value.is_empty() {
                row = row.child(div().flex_none().ml(px(VAL_GAP)).whitespace_nowrap().text_color(rgb(tertiary())).child(next_seg(truncate(&line.value, 32))));
            }
        }
        RowKind::Title(t) => {
            row = row.child(div().flex_none().font_weight(FontWeight::SEMIBOLD).text_color(rgb(text())).child(next_seg(t.clone())));
        }
        RowKind::Columns(c) | RowKind::Cells(c) => {
            let fg = if matches!(e.row.kind, RowKind::Columns(_)) { tertiary() } else { text() };
            let mut tbl = div().flex_none().flex().items_center().font_family(MONO_FONT).text_color(rgb(fg));
            for (i, (txt, right)) in c.iter().enumerate() {
                let w = e.row.widths.get(i).copied().unwrap_or(0) as f32 * MONO_UNIT + 4.;
                let mut cell = div().w(px(w)).flex_none().overflow_hidden().whitespace_nowrap().child(next_seg(txt.clone()));
                if i + 1 < c.len() {
                    cell = cell.mr(px(PAIR_GAP));
                }
                if *right {
                    cell = cell.flex().justify_end();
                }
                tbl = tbl.child(cell);
            }
            row = row.child(tbl);
        }
        RowKind::Pair(p) => {
            let kw = e.row.widths.first().copied().unwrap_or(0) as f32 * MONO_UNIT + 4.;
            let full = if p.full.is_empty() { format!("{}  {}", p.key, p.value) } else { format!("{}  {}\n{}", p.key, p.value, p.full) };
            let mut pair = div()
                .id(("log-pair", e.id))
                .flex_none()
                .flex()
                .items_center()
                .child(div().w(px(kw)).flex_none().overflow_hidden().whitespace_nowrap().text_color(rgb(tertiary())).child(next_seg(p.key.clone())))
                .child(
                    div()
                        .ml(px(PAIR_GAP))
                        .flex_none()
                        .whitespace_nowrap()
                        .text_color(rgb(if p.warn { warning() } else { text() }))
                        .child(next_seg(p.value.clone())),
                );
            if !p.note.is_empty() {
                pair = pair.child(div().ml(px(PAIR_GAP)).flex_none().whitespace_nowrap().text_color(rgb(tertiary())).child(next_seg(note_text(&p.note))));
            }
            row = row.child(pair.tooltip(move |_, cx| tip(full.clone(), cx)));
        }
        RowKind::More { n, report } => {
            let group = e.parent;
            row = row.child(
                div()
                    .id(("log-more", e.id))
                    .flex_none()
                    .cursor_pointer()
                    .text_color(rgb(accent_text()))
                    .hover(|s| s.underline())
                    .child(next_seg(more_text(*n, report)))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if let Some(g) = group {
                            this.console.log.show_all(g);
                            this.console_changed();
                            cx.notify();
                        }
                    })),
            );
        }
    }
    row
}

fn log(this: &Browser, cx: &mut Context<Browser>) -> UniformList {
    let n = this.console.log.len();
    let widest = this.console.log.widest_row();
    crate::scrollbar::list(
        "log",
        n,
        &this.console.scroll,
        cx.processor(|this, range: std::ops::Range<usize>, _w, cx| {
            range
                .filter_map(|i| {
                    let e = this.console.log.shown(i)?.clone();
                    Some(row_el(this, i, &e, cx))
                })
                .collect()
        }),
    )
    .with_horizontal_sizing_behavior(ListHorizontalSizingBehavior::Unconstrained)
    .with_width_from_item(widest)
    .flex_1()
}

fn command_row(this: &Browser, cx: &mut Context<Browser>) -> Div {
    let hint = match this.current_game() {
        Some(g) => trf!("自动加 -g {}", "adds -g {}", vnab_core::text::truncate_start(&g.root().display().to_string(), 40)),
        None => tr!("例：params -g <游戏目录> link extract", "e.g. params -g <game> link extract").to_owned(),
    };
    div()
        .flex_none()
        .flex()
        .items_center()
        .gap_2()
        .px(px(10.))
        .py(px(4.))
        .border_t_1()
        .border_color(rgb(border()))
        .child(div().flex_none().text_size(px(12.)).font_family(MONO_FONT).text_color(rgb(accent_text())).child("vnab ›"))
        .child(div().flex_1().min_w_0().child(this.cmd.clone()))
        .child(div().flex_none().text_size(px(11.)).text_color(rgb(tertiary())).whitespace_nowrap().child(hint))
        .child(button("cmd-run", tr!("运行", "Run"), true, true).on_click(cx.listener(|this, _, _, cx| this.submit_command(cx))))
}

pub fn view(this: &Browser, window: &Window, cx: &mut Context<Browser>) -> impl IntoElement {
    let open = this.settings.console;
    let mut dock = div().flex_none().flex().flex_col().border_t_1().border_color(rgb(border())).bg(rgb(panel()));
    if open {
        let vh = f32::from(window.viewport_size().height);
        let max_h = (vh - 160.).clamp(CONSOLE_MIN, CONSOLE_MAX);
        let h = this.settings.console_height.clamp(CONSOLE_MIN, max_h);
        let log_area = div()
            .id("console-log-area")
            .relative()
            .flex_1()
            .min_h_0()
            .px(px(10.))
            .pb(px(4.))
            .flex()
            .flex_col()
            .cursor(CursorStyle::IBeam)
            .on_mouse_down(MouseButton::Left, cx.listener(log_mouse_down))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|this, ev: &MouseDownEvent, _, cx| {
                    cx.stop_propagation();
                    this.copy_target = CopyTarget::Console;
                    this.open_console_menu(ev.position, cx);
                }),
            )
            .child(log(this, cx))
            .child(crate::touch::no_pan_overlay());
        dock = dock
            .h(px(h))
            .relative()
            .child(header(this, cx))
            .children(tasks(this, cx).map(|t| div().flex_none().px(px(10.)).pb(px(4.)).child(t)))
            .child(log_area)
            .child(command_row(this, cx))
            .child(log_drag_tracker(cx))
            // 顶边高度拖拽条。
            .child(
                div()
                    .id("console-resize")
                    .absolute()
                    .top(px(-3.))
                    .left_0()
                    .right_0()
                    .h(px(6.))
                    .cursor_row_resize()
                    .child(crate::touch::no_pan_overlay())
                    .on_drag(ResizeDrag, |_, _, _, cx| cx.new(|_| Blank))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, ev: &MouseDownEvent, _, _| {
                            this.drag = Some(Drag::Console { y0: f32::from(ev.position.y), h0: this.settings.console_height });
                        }),
                    ),
            );
    } else {
        dock = dock.child(header(this, cx));
    }
    dock
}

#[cfg(test)]
mod tests {
    use super::{Command, parse_command};

    fn engine(id: &str) -> bool {
        matches!(id, "alpha" | "beta" | "gamma")
    }

    fn run(engine: &str, args: &[&str]) -> Command {
        Command::Run { engine: engine.into(), args: args.iter().map(|s| (*s).to_owned()).collect() }
    }

    /// 不确定的进度：那一段从左边外面扫到右边外面，周而复始。
    #[test]
    fn sweep_goes_across() {
        use super::sweep_at;
        assert!((sweep_at(0.) + 0.3).abs() < 1e-6);
        assert!((sweep_at(700.) - 0.35).abs() < 1e-6);
        assert!((sweep_at(1400.) - sweep_at(0.)).abs() < 1e-6);
        assert!((0..1400).all(|ms| (-0.3..=1.).contains(&sweep_at(ms as f32))));
    }

    /// 任务区：高度按行数算、最多露出 4 行（多了滚动），不会被下面的日志压扁；任务多时已完成的自动收起，点过就照点的。
    #[test]
    fn task_area_height_and_folding() {
        use super::{TASK_ROW, TASK_ROWS_MAX, done_folded, tasks_height};
        assert_eq!(tasks_height(0), 0.);
        assert_eq!(tasks_height(1), TASK_ROW);
        assert_eq!(tasks_height(4), tasks_height(9));
        assert!(tasks_height(4) >= 4. * TASK_ROW);
        assert!(!done_folded(None, TASK_ROWS_MAX));
        assert!(done_folded(None, TASK_ROWS_MAX + 1));
        assert!(!done_folded(Some(false), 20));
        assert!(done_folded(Some(true), 1));
    }

    #[test]
    fn command_lines() {
        let g = Some(("alpha", r"D:\My Game"));
        assert_eq!(parse_command("", g, engine), Ok(None));
        assert_eq!(parse_command("  cls ", g, engine), Ok(Some(Command::Clear)));
        assert_eq!(parse_command("clear", None, engine), Ok(Some(Command::Clear)));
        assert_eq!(parse_command("msg export", g, engine), Ok(Some(run("alpha", &["-g", r"D:\My Game", "msg", "export"]))));
        assert_eq!(parse_command("vnab alpha pak extract", g, engine), Ok(Some(run("alpha", &["-g", r"D:\My Game", "pak", "extract"]))));
        assert_eq!(parse_command(r"C:\bin\VNAB.exe msg export", g, engine), Ok(Some(run("alpha", &["-g", r"D:\My Game", "msg", "export"]))));
        // 保留显式传入的游戏目录；切换到其他引擎时不注入当前游戏的 `-g`。
        assert_eq!(parse_command(r#"alpha -g "E:\other game" msg export"#, g, engine), Ok(Some(run("alpha", &["-g", r"E:\other game", "msg", "export"]))));
        assert_eq!(parse_command("beta info", g, engine), Ok(Some(run("beta", &["info"]))));
        assert_eq!(parse_command(r"-g E:\x info", None, engine), Ok(Some(Command::Detect { args: vec!["-g".into(), r"E:\x".into(), "info".into()] })));
        assert!(parse_command("msg export", None, engine).is_err());
        assert_eq!(parse_command("help", None, engine), Ok(Some(Command::Help)));
        assert_eq!(parse_command("identify", g, engine), Ok(Some(Command::Identify(r"D:\My Game".into()))));
        assert_eq!(parse_command("pe game.exe", g, engine), Ok(Some(Command::Pe(vec!["game.exe".into()]))));
        assert_eq!(
            parse_command("unpack game.exe -o out.exe", None, engine),
            Ok(Some(Command::Unpack(vec!["game.exe".into(), "-o".into(), "out.exe".into()])))
        );
    }

    #[test]
    fn freeform_console_selection_copies_exact_substrings_and_cells() {
        use super::{Pos, Sel, row_cells, selection_text};
        use crate::console_log::ConsoleLog;
        use vnab_core::log::{Cat, Group, Line, Pairs, Table};

        let mut log = ConsoleLog::default();
        let mut pairs = Pairs::new("");
        pairs.add("过滤器", "Hxv4, mask 0x011E, offset 0x0126, index C495A62969B7");
        let mut tbl = Table::new(&["封包", "成员", "大小"]);
        tbl.row(["patch@r502.xp3", "5", "11.9 MB"]);
        tbl.row(["patch@r597.xp3", "106", "58.3 MB"]);
        let grp = Group::new(Line::info(Cat::Read, "16 个项")).open().with(pairs).with(tbl);
        log.push(&grp.into(), "20:29:49");

        // 定位 Pair 行：精确选取值里的子串 `mask 0x011E`。
        let pair_row = (0..log.len()).find(|&r| log.shown(r).is_some_and(|e| matches!(e.row.kind, vnab_core::log::RowKind::Pair(_))));
        let Some(pr) = pair_row else {
            assert!(pair_row.is_some(), "expected pair row");
            return;
        };
        let Some(pair_entry) = log.shown(pr) else {
            return;
        };
        let pair_cells = row_cells(pair_entry);
        assert_eq!(pair_cells[0], "过滤器");
        let Some(start) = pair_cells[1].find("mask 0x011E") else {
            assert!(pair_cells[1].contains("mask 0x011E"));
            return;
        };
        let sel_sub = Sel { anchor: Pos { row: pr, cell: 1, idx: start }, head: Pos { row: pr, cell: 1, idx: start + "mask 0x011E".len() } };
        assert_eq!(selection_text(&log, sel_sub), "mask 0x011E");

        // 定位表格首行并跨两行选取文件名到大小：用制表符和 CRLF 拼接。
        let first_tbl = (0..log.len()).find(|&r| log.shown(r).is_some_and(|e| matches!(e.row.kind, vnab_core::log::RowKind::Cells(_))));
        let Some(tr) = first_tbl else {
            assert!(first_tbl.is_some(), "expected table row");
            return;
        };
        let sel_multi = Sel { anchor: Pos { row: tr, cell: 0, idx: 0 }, head: Pos { row: tr + 1, cell: 2, idx: "58.3 MB".len() } };
        assert_eq!(selection_text(&log, sel_multi), "patch@r502.xp3\t5\t11.9 MB\r\npatch@r597.xp3\t106\t58.3 MB");
    }
}
