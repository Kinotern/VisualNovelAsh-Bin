//! 终端输出汇：基于 indicatif 绘制进度条，并在 stderr 按五列格式输出日志。
//!
//! 格式为 `HH:MM:SS ● 类别     正文 ……………… 值`。分组记录先输出标题再缩进输出前若干条成员
//! （其余折叠为“另外 N 个”）；表格按显示宽度对齐（CJK 字符占 2 列）。非终端环境下退化为纯文本：
//! 无 ANSI 颜色，级别圆点改为 `·` `✓` `!` `✗`。

use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use console::Style;
use indicatif::{ProgressBar, ProgressDrawTarget, ProgressStyle};
use vnab_core::log::{CAT_WIDTH, Line, Record, Row, RowKind, align, cells_text, clock, more_text, note_text, rows};
use vnab_core::task::{Level, Sink};
use vnab_core::text::{truncate, width};

fn bar_style() -> ProgressStyle {
    ProgressStyle::with_template("{prefix:>10.cyan.bold} [{bar:32.green/black}] {pos:>6}/{len:<6} {percent:>3}% {msg:.dim} {elapsed:.dim}")
        .map_or_else(|_| ProgressStyle::default_bar(), |s| s.progress_chars("━╸ "))
}

fn spin_style() -> ProgressStyle {
    ProgressStyle::with_template("{prefix:>10.cyan.bold} {spinner} {msg} {elapsed:.dim}").unwrap_or_else(|_| ProgressStyle::default_spinner())
}

/// 时间、级别符号与类别三列及其间隔空格的总显示宽度。
const LEAD: usize = 8 + 1 + 1 + 1 + CAT_WIDTH + 1;

/// 行渲染外观：是否启用颜色以及数值右对齐的目标行宽（`None` 表示纯文本）。
#[derive(Debug, Clone, Copy)]
pub struct Look {
    pub color: bool,
    pub width: Option<usize>,
}

impl Look {
    /// 纯文本模式（日志、管道与单元测试）。
    pub const PLAIN: Self = Self { color: false, width: None };

    fn of_stderr() -> Self {
        let t = console::Term::stderr();
        if t.is_term() { Self { color: console::colors_enabled_stderr(), width: Some(usize::from(t.size().1)) } } else { Self::PLAIN }
    }

    fn paint(self, s: &str, st: &Style) -> String {
        if self.color { st.apply_to(s).to_string() } else { s.to_owned() }
    }
}

fn level_style(level: Level) -> Style {
    match level {
        Level::Info => Style::new().cyan(),
        Level::Ok => Style::new().green(),
        Level::Warn => Style::new().yellow(),
        Level::Error => Style::new().red(),
        Level::Plain | Level::Heading => Style::new().dim(),
    }
}

fn dot(level: Level, look: Look) -> String {
    let plain = match level {
        Level::Info => "·",
        Level::Ok => "✓",
        Level::Warn => "!",
        Level::Error => "✗",
        Level::Plain | Level::Heading => " ",
    };
    if !look.color || plain == " " { plain.to_owned() } else { level_style(level).apply_to("●").to_string() }
}

/// 将正文与数值排版为一行：空间足够时右对齐数值；`lead` 为 `text` 之前的列宽。
fn with_value(lead: usize, text: &str, value: &str, look: Look) -> String {
    if value.is_empty() {
        return text.to_owned();
    }
    let v = look.paint(value, &Style::new().dim());
    let used = lead + width(text) + width(value);
    match look.width {
        Some(w) if used + 2 < w => format!("{text}{}{v}", " ".repeat(w - 1 - used)),
        _ => format!("{text}  {v}"),
    }
}

fn line_text(l: &Line, look: Look, indent: usize, time: &str) -> String {
    let mut text = l.text.clone();
    if !l.full.is_empty() && !l.text.contains(&l.full) && look.width.is_none() {
        // 纯文本模式保留完整路径或哈希。
        text = format!("{text} [{}]", l.full);
    }
    let body = format!("{}{}", " ".repeat(indent), with_value(LEAD + indent, &text, &l.value, look));
    let strong = l.total || l.level == Level::Heading;
    let body = if strong { look.paint(&body, &Style::new().bold()) } else { body };
    let cat = look.paint(&align(&truncate(&l.cat, CAT_WIDTH), CAT_WIDTH, false), &level_style(l.level));
    format!("{} {} {cat} {body}", look.paint(time, &Style::new().dim()), dot(l.level, look))
}

/// 将单条日志记录渲染为终端显示的文本行列表。
#[must_use]
pub fn render(r: &Record, look: Look, time: &str) -> Vec<String> {
    let lead = " ".repeat(LEAD);
    let mut out = Vec::new();
    let list: Vec<Row> = rows(r);
    for row in list.iter().filter(|x| !x.extra) {
        let indent = usize::from(row.depth) * 2;
        let pad = format!("{lead}{}", " ".repeat(indent));
        match &row.kind {
            RowKind::Line { line, .. } if line.level == Level::Plain && line.cat.is_empty() => {
                // 顶层无类别的纯文本行（帮助、用法等）原样独立输出。
                if row.depth == 0 {
                    out.push(line.text.clone());
                } else {
                    out.push(format!("{pad}{}", with_value(LEAD + indent, &line.text, &line.value, look)));
                }
            }
            RowKind::Line { line, .. } => out.push(line_text(line, look, indent, time)),
            RowKind::Title(t) => out.push(format!("{pad}{}", look.paint(t, &Style::new().bold()))),
            RowKind::Columns(c) => out.push(format!("{pad}{}", look.paint(&cells_text(c, &row.widths), &Style::new().dim()))),
            RowKind::Cells(c) => out.push(format!("{pad}{}", cells_text(c, &row.widths))),
            RowKind::Pair(p) => {
                let key = look.paint(&align(&p.key, row.widths.first().copied().unwrap_or(0), false), &Style::new().dim());
                let value = if p.warn { look.paint(&p.value, &Style::new().yellow()) } else { p.value.clone() };
                let mut s = format!("{pad}{key}  {value}");
                if !p.note.is_empty() {
                    s = format!("{s}  {}", look.paint(&note_text(&p.note), &Style::new().dim()));
                }
                out.push(s);
            }
            RowKind::More { n, report } => out.push(format!("{pad}{}", look.paint(&more_text(*n, report), &Style::new().dim()))),
        }
    }
    out
}

/// 将任务输出写入终端的实现。
pub struct Terminal {
    bar: Mutex<Option<ProgressBar>>,
    look: Look,
    trace: vnab_core::run_log::TaskTrace,
}

impl Default for Terminal {
    fn default() -> Self {
        Self { bar: Mutex::new(None), look: Look::of_stderr(), trace: vnab_core::run_log::TaskTrace::new() }
    }
}

impl Terminal {
    fn print(&self, lines: &[String]) {
        let bar = self.bar.lock().unwrap_or_else(PoisonError::into_inner);
        let out = || lines.iter().for_each(|l| eprintln!("{l}"));
        match bar.as_ref() {
            Some(pb) => pb.suspend(out),
            None => out(),
        }
    }
}

impl Drop for Terminal {
    fn drop(&mut self) {
        if let Some(pb) = self.bar.lock().unwrap_or_else(PoisonError::into_inner).take() {
            pb.finish_and_clear();
        }
    }
}

impl Sink for Terminal {
    fn record(&self, r: &Record) {
        vnab_core::run_log::record(r);
        self.print(&render(r, self.look, &clock()));
    }

    fn stdout(&self, text: &str) {
        use std::io::Write as _;
        let bar = self.bar.lock().unwrap_or_else(PoisonError::into_inner);
        let out = || {
            let mut so = std::io::stdout().lock();
            let _ = so.write_all(text.as_bytes());
            let _ = so.flush();
        };
        match bar.as_ref() {
            Some(pb) => pb.suspend(out),
            None => out(),
        }
    }

    fn stage(&self, title: &str, total: u64) {
        self.trace.stage(title, total);
        let target = if self.look.width.is_some() { ProgressDrawTarget::stderr_with_hz(12) } else { ProgressDrawTarget::hidden() };
        let pb = ProgressBar::with_draw_target(Some(total), target);
        pb.set_style(if total == 0 { spin_style() } else { bar_style() });
        pb.set_prefix(truncate(title, 10));
        pb.enable_steady_tick(Duration::from_millis(120));
        if let Some(old) = self.bar.lock().unwrap_or_else(PoisonError::into_inner).replace(pb) {
            old.finish_and_clear();
        }
    }

    fn progress(&self, done: u64, total: u64) {
        self.trace.progress(done, total);
        let bar = self.bar.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(pb) = bar.as_ref() {
            if total > 0 && pb.length() != Some(total) {
                pb.set_length(total);
                pb.set_style(bar_style());
            }
            pb.set_position(done);
        }
    }

    fn detail(&self, text: &str) {
        self.trace.detail(text);
        let bar = self.bar.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(pb) = bar.as_ref() {
            let msg = match self.look.width {
                Some(w) => truncate(text, w.saturating_sub(74).max(16)),
                None => text.to_owned(),
            };
            pb.set_message(msg);
        }
    }

    fn end_stage(&self, line: Option<&Line>) {
        self.trace.end();
        if let Some(pb) = self.bar.lock().unwrap_or_else(PoisonError::into_inner).take() {
            pb.finish_and_clear();
        }
        if let Some(l) = line {
            self.record(&Record::Line(l.clone()));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use vnab_core::log::{Cat, Group, Pairs, Table};

    #[test]
    fn plain_text_columns() {
        let l = Line::ok(Cat::Unpack, "data → archive/out/data").value("1 806 个成员");
        let out = render(&Record::Line(l), Look::PLAIN, "12:00:00");
        assert_eq!(out, [format!("12:00:00 ✓ {} data → archive/out/data  1 806 个成员", align(Cat::Unpack.name(), CAT_WIDTH, false))]);
        // 终端模式下数值按设定行宽右对齐。
        let l = Line::info(Cat::Read, "读取 2 个封包").value("3 个成员");
        let out = render(&Record::Line(l), Look { color: false, width: Some(60) }, "12:00:00");
        assert_eq!(width(&out[0]), 59, "{out:?}");
        assert!(out[0].ends_with("3 个成员"));
    }

    #[test]
    fn groups_tables_and_pairs() {
        let mut t = Table::new(&["封包", "成员>"]);
        t.row(["data.xp3", "1 806"]);
        t.row(["スクリプト.xp3", "12"]);
        t.row(["c.xp3", "1"]);
        let g = Group::new(Line::info(Cat::Read, "读取 3 个封包")).shown(2).with(t);
        let out = render(&Record::Group(g), Look::PLAIN, "12:00:00");
        let lead = " ".repeat(LEAD + 2);
        assert_eq!(out.len(), 5, "{out:#?}");
        assert_eq!(out[1], format!("{lead}封包             成员"));
        assert_eq!(out[2], format!("{lead}data.xp3        1 806"));
        assert_eq!(out[3], format!("{lead}スクリプト.xp3     12"));
        assert_eq!(out[4], format!("{lead}{}", more_text(1, "")));
        let mut kv = Pairs::new("游戏");
        kv.add("游戏目录", "05#Role");
        kv.note("加密", "无", "封包头");
        let out = render(&Record::Pairs(kv), Look::PLAIN, "12:00:00");
        assert_eq!(out[2], format!("{}加密      无  {}", " ".repeat(LEAD), note_text("封包头")));
        // 帮助文本保持原样输出。
        assert_eq!(render(&Record::Line(Line::plain("用法：vnab")), Look::PLAIN, "t"), ["用法：vnab"]);
    }

    #[test]
    fn indented_values_do_not_double_count_lead_or_indent() {
        let look = Look { color: false, width: Some(60) };
        // 分组内缩进的普通行：右对齐数值末位落在第 59 列。
        let inner = Line::info(Cat::Read, "child").value("42");
        let g = Group::new(Line::info(Cat::Read, "head").value("1")).open().with(inner);
        let out = render(&Record::Group(g), look, "12:00:00");
        assert_eq!(out.len(), 2, "{out:#?}");
        assert_eq!(width(&out[0]), 59, "head: {out:?}");
        assert_eq!(width(&out[1]), 59, "indented line: {out:?}");
        assert!(out[1].ends_with("42"));

        // 分组内缩进的带数值纯文本行：前导宽为 LEAD + indent，不可重复累加。
        let plain_inner = Line::plain("item").value("99");
        let g2 = Group::new(Line::info(Cat::Read, "head")).open().with(plain_inner);
        let out2 = render(&Record::Group(g2), look, "12:00:00");
        assert_eq!(out2.len(), 2, "{out2:#?}");
        assert_eq!(width(&out2[1]), 59, "indented plain line: {out2:?}");
        assert!(out2[1].ends_with("99"));
    }

    #[test]
    fn terminal_detail_and_drop_are_safe() {
        let term = Terminal { bar: Mutex::new(None), look: Look::PLAIN, trace: vnab_core::run_log::TaskTrace::new() };
        term.stage("test", 10);
        term.detail("a very long detail message");
        term.progress(3, 10);
        drop(term);
    }
}
