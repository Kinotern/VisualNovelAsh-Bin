//! 控制台的结构化记录：统一规定行样式以及数字、大小、用时、路径与哈希的格式。
//!
//! 一行五列：时间、级别色点、类别（[`Cat`]）、正文、右侧值。几行说的是同一件事时折成一组（[`Group`]），
//! 成员列表是表格（[`Table`]），游戏概览是键值块（[`Pairs`]）。界面和终端照同样的列画。

use std::fmt;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::task::Level;
use crate::text::width;

// ------------------------------------------------------------------ 类别

/// 类别词：固定的枚举表，界面上占固定宽度。动词用原形，结果写在正文里。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Cat {
    /// 认出引擎、游戏目录。
    Identify,
    /// 游戏概览（`info`）。
    Overview,
    /// 读封包、读文件、读表。
    Read,
    /// 列出封包成员、图层、存档。
    List,
    /// 解包（成员原样取出）。
    Unpack,
    /// 导出（转换成可编辑的形式）。
    Export,
    /// 导入（可编辑的形式转回去）。
    Import,
    /// 回封（写回封包）。
    Pack,
    /// 回编（文本、反汇编编回二进制）。
    Build,
    /// 保存（界面里保存、写出一个文件）。
    Save,
    /// 检查（流程、一致性的检查报告）。
    Check,
    /// 核对（和原文件、引擎的数据对照）。
    Verify,
    /// 编码（读写用的编码、解不出的字节）。
    Encoding,
    /// 密钥、哈希。
    Key,
    /// 配置（命令用的配置文件、配置段、选项）。
    Config,
    /// 跳过（不处理的项）。
    Skip,
    /// 注意（要人看一眼的地方）。
    Note,
    /// 单项失败的汇总。
    Failed,
    /// 命令的合计。
    Total,
    /// 预览。
    Preview,
    /// 查看器（立绘、CG）。
    Viewer,
    /// 移植数据包。
    Port,
    /// 命令行：用法、报错。
    Command,
    /// 帮助文字。
    Help,
    /// 界面设置。
    Settings,
    /// 插件。
    Plugin,
    /// 任务：开始、结束、取消。
    Task,
}

impl Cat {
    /// 当前界面语言的类别词。
    #[must_use]
    pub fn name(self) -> &'static str {
        let (zh, en) = self.words();
        tr!(zh, en)
    }

    /// 两种语言的类别词（中文，英文）。
    #[must_use]
    pub fn words(self) -> (&'static str, &'static str) {
        match self {
            Self::Identify => ("识别", "Identify"),
            Self::Overview => ("概览", "Overview"),
            Self::Read => ("读取", "Read"),
            Self::List => ("列出", "List"),
            Self::Unpack => ("解包", "Unpack"),
            Self::Export => ("导出", "Export"),
            Self::Import => ("导入", "Import"),
            Self::Pack => ("回封", "Pack"),
            Self::Build => ("回编", "Build"),
            Self::Save => ("保存", "Save"),
            Self::Check => ("检查", "Check"),
            Self::Verify => ("核对", "Verify"),
            Self::Encoding => ("编码", "Encoding"),
            Self::Key => ("密钥", "Key"),
            Self::Config => ("配置", "Config"),
            Self::Skip => ("跳过", "Skip"),
            Self::Note => ("注意", "Note"),
            Self::Failed => ("失败", "Failed"),
            Self::Total => ("合计", "Total"),
            Self::Preview => ("预览", "Preview"),
            Self::Viewer => ("查看器", "Viewer"),
            Self::Port => ("移植", "Port"),
            Self::Command => ("命令", "Command"),
            Self::Help => ("帮助", "Help"),
            Self::Settings => ("设置", "Settings"),
            Self::Plugin => ("插件", "Plugin"),
            Self::Task => ("任务", "Task"),
        }
    }

    /// 记录里写的类别词（任何一种语言）换成现在的界面语言；不是类别词（旧插件的标题、封包名）的给 None。
    /// 切换语言后控制台已经显示的行照它重写类别列。
    #[must_use]
    pub fn relabel(word: &str) -> Option<&'static str> {
        Self::ALL.into_iter().find(|c| c.words().0 == word || c.words().1 == word).map(Self::name)
    }

    /// 全部类别（文档、测试用）。
    pub const ALL: [Self; 27] = [
        Self::Identify,
        Self::Overview,
        Self::Read,
        Self::List,
        Self::Unpack,
        Self::Export,
        Self::Import,
        Self::Pack,
        Self::Build,
        Self::Save,
        Self::Check,
        Self::Verify,
        Self::Encoding,
        Self::Key,
        Self::Config,
        Self::Skip,
        Self::Note,
        Self::Failed,
        Self::Total,
        Self::Preview,
        Self::Viewer,
        Self::Port,
        Self::Command,
        Self::Help,
        Self::Settings,
        Self::Plugin,
        Self::Task,
    ];
}

impl fmt::Display for Cat {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

/// 类别列的宽度（显示列，汉字算 2）：四个汉字。
pub const CAT_WIDTH: usize = 8;

// ------------------------------------------------------------------ 记录

/// 一行：级别、类别、正文、右侧值。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Line {
    pub level: Level,
    /// 类别词（[`Cat::name`]；旧插件发来的是它自己的标题）。
    pub cat: String,
    /// 一句话。
    pub text: String,
    /// 右侧值：用时、计数、比例、对象名。
    pub value: String,
    /// 正文里缩短了的东西的全文（完整路径、完整哈希）：悬停显示、点一下复制。空 = 正文就是全文。
    pub full: String,
    /// 合计行（灰底）。
    pub total: bool,
}

impl Line {
    #[must_use]
    pub fn new(level: Level, cat: Cat, text: impl Into<String>) -> Self {
        Self { level, cat: cat.name().to_owned(), text: text.into(), ..Self::default() }
    }

    #[must_use]
    pub fn info(cat: Cat, text: impl Into<String>) -> Self {
        Self::new(Level::Info, cat, text)
    }

    #[must_use]
    pub fn ok(cat: Cat, text: impl Into<String>) -> Self {
        Self::new(Level::Ok, cat, text)
    }

    #[must_use]
    pub fn warn(cat: Cat, text: impl Into<String>) -> Self {
        Self::new(Level::Warn, cat, text)
    }

    #[must_use]
    pub fn error(cat: Cat, text: impl Into<String>) -> Self {
        Self::new(Level::Error, cat, text)
    }

    /// 没有级别、没有类别的一行（组里的明细、帮助文字）。
    #[must_use]
    pub fn plain(text: impl Into<String>) -> Self {
        Self { text: text.into(), ..Self::default() }
    }

    /// 右侧值。
    #[must_use]
    pub fn value(mut self, v: impl Into<String>) -> Self {
        self.value = v.into();
        self
    }

    /// 全文（悬停、复制）。
    #[must_use]
    pub fn full(mut self, f: impl Into<String>) -> Self {
        self.full = f.into();
        self
    }

    /// 正文后面接 `→ 路径`（按 [`path`] 写成相对的），完整路径放进 [`Line::full`]。正文为空时就是 `→ 路径`。
    #[must_use]
    pub fn to(mut self, p: &Path, bases: &[&Path]) -> Self {
        let shown = path(p, bases);
        self.text = if self.text.is_empty() { format!("→ {shown}") } else { format!("{} → {shown}", self.text) };
        self.full = p.display().to_string();
        self
    }

    /// 正文里写了相对路径 / 缩短的哈希时，把完整的路径放进 [`Line::full`]。
    #[must_use]
    pub fn full_path(self, p: &Path) -> Self {
        self.full(p.display().to_string())
    }

    /// 标成合计行。
    #[must_use]
    pub fn total(mut self) -> Self {
        self.total = true;
        self
    }

    /// 复制、纯文本时的样子：`类别  正文  值`。
    #[must_use]
    pub fn plain_text(&self) -> String {
        let text = if self.full.is_empty() || self.text.contains(&self.full) { self.text.clone() } else { format!("{} [{}]", self.text, self.full) };
        let mut s = if self.cat.is_empty() { text } else { format!("{}  {text}", self.cat) };
        if !self.value.is_empty() {
            s.push_str("  ");
            s.push_str(&self.value);
        }
        s
    }
}

/// 键值块的一行：标签、值、附注（显示成灰色的 `— 依据：…`，附注只写依据本身）。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Pair {
    pub key: String,
    pub value: String,
    pub note: String,
    /// 值里缩短了的东西的全文。
    pub full: String,
    /// 这一项要注意（显示成警告色）。
    pub warn: bool,
}

/// 键值块：标签列 + 值列。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Pairs {
    /// 块的标题（空 = 没有）。
    pub title: String,
    pub rows: Vec<Pair>,
}

impl Pairs {
    #[must_use]
    pub fn new(title: impl Into<String>) -> Self {
        Self { title: title.into(), rows: Vec::new() }
    }

    /// 加一行。
    pub fn add(&mut self, key: impl Into<String>, value: impl Into<String>) -> &mut Pair {
        self.rows.push(Pair { key: key.into(), value: value.into(), ..Pair::default() });
        let n = self.rows.len() - 1;
        &mut self.rows[n]
    }

    /// 加一行，带依据。
    pub fn note(&mut self, key: impl Into<String>, value: impl Into<String>, note: impl Into<String>) -> &mut Pair {
        let p = self.add(key, value);
        p.note = note.into();
        p
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }
}

/// 附注的写法：`— 依据：…`。
#[must_use]
pub fn note_text(note: &str) -> String {
    trf!("— 依据：{note}", "— based on: {note}")
}

/// 表格的一列。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Column {
    pub name: String,
    /// 右对齐（数字、大小）。
    pub right: bool,
}

/// 表格：列名 + 行。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Table {
    pub columns: Vec<Column>,
    pub rows: Vec<Vec<String>>,
}

impl Table {
    /// 列：名字以 `>` 结尾的右对齐（`>` 不显示），如 `["封包", "成员>", "大小>"]`。
    #[must_use]
    pub fn new<S: AsRef<str>>(columns: &[S]) -> Self {
        let columns = columns
            .iter()
            .map(|c| {
                let c = c.as_ref();
                match c.strip_suffix('>') {
                    Some(n) => Column { name: n.to_owned(), right: true },
                    None => Column { name: c.to_owned(), right: false },
                }
            })
            .collect();
        Self { columns, rows: Vec::new() }
    }

    /// 加一行；格子数和列数不一样时补空 / 截掉。
    pub fn row<S: Into<String>>(&mut self, cells: impl IntoIterator<Item = S>) {
        let mut r: Vec<String> = cells.into_iter().map(Into::into).collect();
        r.resize(self.columns.len(), String::new());
        self.rows.push(r);
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }

    /// 每列的显示宽度（列名和格子取最宽）。
    #[must_use]
    pub fn widths(&self) -> Vec<usize> {
        let mut w: Vec<usize> = self.columns.iter().map(|c| width(&c.name)).collect();
        for r in &self.rows {
            for (i, c) in r.iter().enumerate() {
                if let Some(x) = w.get_mut(i) {
                    *x = (*x).max(width(c));
                }
            }
        }
        w
    }

    /// 按列对齐的文字行（第一行是列名），列之间隔两格。终端、复制用。
    #[must_use]
    pub fn lines(&self) -> Vec<String> {
        let w = self.widths();
        let line = |cells: &mut dyn Iterator<Item = (&str, bool)>| -> String {
            let parts: Vec<String> = cells.enumerate().map(|(i, (c, right))| align(c, w.get(i).copied().unwrap_or(0), right)).collect();
            parts.join("  ").trim_end().to_owned()
        };
        let mut out = vec![line(&mut self.columns.iter().map(|c| (c.name.as_str(), c.right)))];
        for r in &self.rows {
            out.push(line(&mut r.iter().zip(&self.columns).map(|(c, col)| (c.as_str(), col.right))));
        }
        out
    }
}

/// 补空格到 `w` 列（汉字算 2），`right` 时补在左边。
#[must_use]
pub fn align(s: &str, w: usize, right: bool) -> String {
    let pad = " ".repeat(w.saturating_sub(width(s)));
    if right { format!("{pad}{s}") } else { format!("{s}{pad}") }
}

/// 一条记录。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Record {
    Line(Line),
    /// 一组：汇总一行，展开是成员。
    Group(Group),
    Pairs(Pairs),
    Table(Table),
}

impl From<Line> for Record {
    fn from(l: Line) -> Self {
        Self::Line(l)
    }
}

impl From<Group> for Record {
    fn from(g: Group) -> Self {
        Self::Group(g)
    }
}

impl From<Pairs> for Record {
    fn from(p: Pairs) -> Self {
        Self::Pairs(p)
    }
}

impl From<Table> for Record {
    fn from(t: Table) -> Self {
        Self::Table(t)
    }
}

/// 一组：汇总行 + 成员（明细行、表格、键值块）。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Group {
    pub head: Line,
    pub body: Vec<Record>,
    /// 界面上一开始就展开。
    pub open: bool,
    /// 展开后先显示几项（表格的行、明细行），其余折成“另外 N 个”；0 = 全部显示。终端也只印这么多。
    pub shown: u32,
    /// 完整列表所在的报告文件（终端在“另外 N 个”后面写出来）。
    pub report: String,
}

/// 组里默认先显示的项数。
pub const SHOWN: u32 = 10;

impl Group {
    /// 一组，默认折起、展开后先显示 [`SHOWN`] 项。
    #[must_use]
    pub fn new(head: Line) -> Self {
        Self { head, body: Vec::new(), open: false, shown: SHOWN, report: String::new() }
    }

    /// 一开始就展开。
    #[must_use]
    pub fn open(mut self) -> Self {
        self.open = true;
        self
    }

    /// 展开后先显示 `n` 项（0 = 全部）。
    #[must_use]
    pub fn shown(mut self, n: u32) -> Self {
        self.shown = n;
        self
    }

    /// 全部显示（成员列表这种，本来就是要看全的）。
    #[must_use]
    pub fn all(self) -> Self {
        self.shown(0)
    }

    /// 完整列表在报告文件里：右侧值写报告路径（`shown` 是给人看的写法，`full` 是完整路径）。
    #[must_use]
    pub fn report(mut self, shown: impl Into<String>, full: &Path) -> Self {
        self.head.value = shown.into();
        self.head.full = full.display().to_string();
        self.report = self.head.full.clone();
        self
    }

    /// 加一个成员。
    #[must_use]
    pub fn with(mut self, r: impl Into<Record>) -> Self {
        self.body.push(r.into());
        self
    }

    /// 加一个成员。
    pub fn push(&mut self, r: impl Into<Record>) {
        self.body.push(r.into());
    }

    /// 明细行（每条一行，没有级别）。
    #[must_use]
    pub fn list<S: AsRef<str>>(mut self, items: &[S]) -> Self {
        self.body.extend(items.iter().map(|s| Record::Line(Line::plain(s.as_ref()))));
        self
    }

    /// 成员里的项数（表格的行、明细行）。
    #[must_use]
    pub fn items(&self) -> usize {
        self.body.iter().map(Record::items).sum()
    }
}

impl Record {
    /// 记录里能折起来的项数（表格的行、键值块的行、一行算 1）。
    #[must_use]
    pub fn items(&self) -> usize {
        match self {
            Self::Line(_) => 1,
            Self::Group(g) => g.items().max(1),
            Self::Pairs(p) => p.rows.len(),
            Self::Table(t) => t.rows.len(),
        }
    }

    /// 只有一行文字的样子（旧的接收方、复制用）：`(级别, 类别, 正文)` 一行一条，组和表格按列对齐、缩进两格。
    #[must_use]
    pub fn flatten(&self) -> Vec<(Level, String, String)> {
        let mut out = Vec::new();
        self.flatten_into(&mut out, "");
        out
    }

    fn flatten_into(&self, out: &mut Vec<(Level, String, String)>, indent: &str) {
        let text = |l: &Line| {
            let mut t = if l.full.is_empty() || l.text.contains(&l.full) { l.text.clone() } else { format!("{} [{}]", l.text, l.full) };
            if !l.value.is_empty() {
                t = format!("{t} · {}", l.value);
            }
            format!("{indent}{t}")
        };
        match self {
            Self::Line(l) => out.push((l.level, l.cat.clone(), text(l))),
            Self::Group(g) => {
                out.push((g.head.level, g.head.cat.clone(), text(&g.head)));
                let inner = format!("{indent}  ");
                let limit = if g.shown == 0 { usize::MAX } else { g.shown as usize };
                let mut left = limit;
                let mut hidden = 0;
                for r in &g.body {
                    let n = r.items();
                    if left == 0 {
                        hidden += n;
                        continue;
                    }
                    match r {
                        Self::Table(t) if t.rows.len() > left => {
                            let cut = Table { columns: t.columns.clone(), rows: t.rows.iter().take(left).cloned().collect() };
                            hidden += t.rows.len() - left;
                            left = 0;
                            Self::Table(cut).flatten_into(out, &inner);
                        }
                        _ => {
                            left = left.saturating_sub(n);
                            r.flatten_into(out, &inner);
                        }
                    }
                }
                if hidden > 0 {
                    out.push((Level::Plain, String::new(), format!("{inner}{}", more_text(hidden, &g.report))));
                }
            }
            Self::Pairs(p) => {
                if !p.title.is_empty() {
                    out.push((Level::Heading, String::new(), format!("{indent}{}", p.title)));
                }
                let w = p.rows.iter().map(|r| width(&r.key)).max().unwrap_or(0);
                for r in &p.rows {
                    let mut t = format!("{indent}{}  {}", align(&r.key, w, false), r.value);
                    if !r.note.is_empty() {
                        t = format!("{t}  {}", note_text(&r.note));
                    }
                    out.push((if r.warn { Level::Warn } else { Level::Plain }, String::new(), t));
                }
            }
            Self::Table(t) => {
                for l in t.lines() {
                    out.push((Level::Plain, String::new(), format!("{indent}{l}")));
                }
            }
        }
    }
}

// ------------------------------------------------------------------ 显示用的行

/// 一条记录摊开后的一行（界面、终端照它画）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RowKind {
    /// 一行；组的汇总行也是它（`head` 为真）。
    Line { line: Line, head: bool },
    /// 键值块的标题。
    Title(String),
    /// 表格的列名：(名字, 右对齐)。
    Columns(Vec<(String, bool)>),
    /// 表格的一行。
    Cells(Vec<(String, bool)>),
    /// 键值块的一行。
    Pair(Pair),
    /// “另外 N 个”。
    More { n: usize, report: String },
}

/// 摊开的一行。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Row {
    pub kind: RowKind,
    /// 缩进的层数（组的成员比汇总行深一层）。
    pub depth: u16,
    /// 所在的组：同一批摊开的行里，那个组汇总行的下标。
    pub group: Option<usize>,
    /// 超出组的“先显示几项”，点了“另外 N 个”才显示。
    pub extra: bool,
    /// 表格的列宽 / 键值块的标签宽（显示列）。
    pub widths: Vec<usize>,
    /// 组一开始就展开（只对汇总行有意义）。
    pub open: bool,
}

/// 把一条记录摊成显示用的行。
#[must_use]
pub fn rows(r: &Record) -> Vec<Row> {
    let mut out = Vec::new();
    push_rows(r, 0, None, false, &mut out);
    out
}

fn push_rows(r: &Record, depth: u16, group: Option<usize>, extra: bool, out: &mut Vec<Row>) {
    let row = |kind, widths: Vec<usize>, extra| Row { kind, depth, group, extra, widths, open: false };
    match r {
        Record::Line(l) => out.push(row(RowKind::Line { line: l.clone(), head: false }, Vec::new(), extra)),
        Record::Pairs(p) => {
            let w = vec![p.rows.iter().map(|x| width(&x.key)).max().unwrap_or(0)];
            if !p.title.is_empty() {
                out.push(row(RowKind::Title(p.title.clone()), Vec::new(), extra));
            }
            out.extend(p.rows.iter().map(|x| row(RowKind::Pair(x.clone()), w.clone(), extra)));
        }
        Record::Table(t) => push_table(t, depth, group, extra, usize::MAX, out),
        Record::Group(g) => {
            let at = out.len();
            out.push(Row { open: g.open, ..row(RowKind::Line { line: g.head.clone(), head: true }, Vec::new(), extra) });
            let mut left = if g.shown == 0 { usize::MAX } else { g.shown as usize };
            let mut hidden = 0;
            for b in &g.body {
                let n = b.items();
                match b {
                    Record::Table(t) => {
                        push_table(t, depth + 1, Some(at), extra, left, out);
                        hidden += n.saturating_sub(left);
                        left = left.saturating_sub(n);
                    }
                    _ => {
                        if left == 0 {
                            hidden += n;
                        }
                        push_rows(b, depth + 1, Some(at), extra || left == 0, out);
                        left = left.saturating_sub(n);
                    }
                }
            }
            if hidden > 0 {
                out.push(Row {
                    kind: RowKind::More { n: hidden, report: g.report.clone() },
                    depth: depth + 1,
                    group: Some(at),
                    extra,
                    widths: Vec::new(),
                    open: false,
                });
            }
        }
    }
}

fn push_table(t: &Table, depth: u16, group: Option<usize>, extra: bool, shown: usize, out: &mut Vec<Row>) {
    let w = t.widths();
    let row = |kind, extra| Row { kind, depth, group, extra, widths: w.clone(), open: false };
    out.push(row(RowKind::Columns(t.columns.iter().map(|c| (c.name.clone(), c.right)).collect()), extra || shown == 0));
    for (i, r) in t.rows.iter().enumerate() {
        let cells = r.iter().zip(&t.columns).map(|(c, col)| (c.clone(), col.right)).collect();
        out.push(row(RowKind::Cells(cells), extra || i >= shown));
    }
}

/// 一行表格的文字：按列宽对齐，列间两格。
#[must_use]
pub fn cells_text(cells: &[(String, bool)], widths: &[usize]) -> String {
    let parts: Vec<String> = cells.iter().enumerate().map(|(i, (c, right))| align(c, widths.get(i).copied().unwrap_or(0), *right)).collect();
    parts.join("  ").trim_end().to_owned()
}

/// “另外 N 个”（有报告文件时带上它）。
#[must_use]
pub fn more_text(n: usize, report: &str) -> String {
    if report.is_empty() {
        trf!("另外 {} 个", "{} more", count(n))
    } else {
        trf!("另外 {} 个，完整列表见 {}", "{} more; full list in {}", count(n), report)
    }
}

// ------------------------------------------------------------------ 数字、单位

/// 计数：千分位用空格（`18 562`）。
#[must_use]
pub fn count(n: impl TryInto<u64>) -> String {
    let n: u64 = n.try_into().unwrap_or(u64::MAX);
    let digits = n.to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(' ');
        }
        out.push(c);
    }
    out
}

/// 字节数：`512 B`、`1.5 KB`、`12.3 MB`、`1.2 GB`（按 1024 进位，和资源管理器一样，一位小数）。
#[must_use]
pub fn size(bytes: u64) -> String {
    let b = bytes as f64;
    match bytes {
        n if n >= 1 << 30 => format!("{:.1} GB", b / f64::from(1u32 << 30)),
        n if n >= 1 << 20 => format!("{:.1} MB", b / f64::from(1u32 << 20)),
        n if n >= 1 << 10 => format!("{:.1} KB", b / 1024.0),
        n => format!("{n} B"),
    }
}

/// 用时：`0.4 s`、`2.9 s`、`3 min 05 s`（两种语言一样）。
#[must_use]
pub fn secs(s: f64) -> String {
    if s < 60.0 {
        format!("{s:.1} s")
    } else {
        let t = s.round() as u64;
        format!("{} min {:02} s", t / 60, t % 60)
    }
}

/// 比例：`3 / 20`。
#[must_use]
pub fn ratio(a: impl TryInto<u64>, b: impl TryInto<u64>) -> String {
    format!("{} / {}", count(a), count(b))
}

/// 长哈希、密钥缩写成头 8 尾 5：`7912C417…1E228`；短的原样。全文放进 [`Line::full`]。
#[must_use]
pub fn hash(h: &str) -> String {
    let chars: Vec<char> = h.chars().collect();
    if chars.len() <= 16 {
        return h.to_owned();
    }
    let head: String = chars.iter().take(8).collect();
    let tail: String = chars.iter().skip(chars.len() - 5).collect();
    format!("{head}…{tail}")
}

/// 路径的写法：在 `bases` 里第一个包含它的目录之下就写相对路径（`archive/out/data`），用 `/` 分隔；
/// 都不在就写完整路径。`bases` 一般是工作目录（输出根）、游戏目录。完整路径另外放进 [`Line::full`]。
#[must_use]
pub fn path(p: &Path, bases: &[&Path]) -> String {
    for b in bases {
        if let Ok(r) = p.strip_prefix(b) {
            let parts: Vec<String> = r.components().map(|c| c.as_os_str().to_string_lossy().into_owned()).collect();
            if parts.is_empty() {
                // 就是这个目录本身：写它的名字。
                return b.file_name().map_or_else(|| p.display().to_string(), |n| n.to_string_lossy().into_owned());
            }
            return parts.join("/");
        }
    }
    p.display().to_string()
}

/// 判断中文名词前是否已经自带量词（避免拼出 `"5 个份文本"` / `"3 个张图"` / `"2 个项"`）。
fn has_zh_measure(s: &str) -> bool {
    matches!(s.chars().next(), Some('张' | '份' | '条' | '段' | '组' | '页' | '处' | '项' | '句' | '行' | '帧' | '步' | '种' | '类' | '块'))
}

/// “N 个名词”：数量照 [`count`] 写。名词由调用的人按实际是什么给（成员、脚本、图、文件……）；
/// 若中文已带独立量词（如 `"份文本"` / `"张图"` / `"条指令"` / `"项"`）则不重复拼 `"个"`；
/// 英文给复数，数量是 1 时换成单数（[`singular`]）。
#[must_use]
pub fn items(n: impl TryInto<u64>, zh_noun: &str, en_noun: &str) -> String {
    let n: u64 = n.try_into().unwrap_or(u64::MAX);
    if crate::i18n::zh() {
        if has_zh_measure(zh_noun) {
            format!("{} {zh_noun}", count(n))
        } else {
            let noun = zh_noun.strip_prefix('个').unwrap_or(zh_noun);
            format!("{} 个{noun}", count(n))
        }
    } else if n == 1 {
        format!("1 {}", singular(en_noun))
    } else {
        format!("{} {en_noun}", count(n))
    }
}

/// 英文名词的单数（最后一个词）：`files` → `file`、`entries` → `entry`、`matches` → `match`、`loose files` → `loose file`；
/// 不是复数的原样。
#[must_use]
pub fn singular(plural: &str) -> String {
    let (head, last) = plural.rsplit_once(' ').map_or(("", plural), |(h, l)| (h, l));
    let one = if let Some(s) = last.strip_suffix("ies") {
        format!("{s}y")
    } else if ["ches", "shes", "sses", "xes"].iter().any(|e| last.ends_with(e)) {
        last[..last.len() - 2].to_owned()
    } else if let Some(s) = last.strip_suffix('s').filter(|s| !s.ends_with('s')) {
        s.to_owned()
    } else {
        last.to_owned()
    };
    if head.is_empty() { one } else { format!("{head} {one}") }
}

/// 英文“N 个名词”的名词：数量是 1 时给单数，其余给复数。用在 `trf!` 里手写数量的地方。
#[must_use]
pub fn noun(n: impl TryInto<u64>, en_plural: &str) -> String {
    if n.try_into().ok() == Some(1) { singular(en_plural) } else { en_plural.to_owned() }
}

/// 英文随数量变化的动词或词形：数量是 1 时给 `singular`（如 `"is"`、`"was"`），其余给 `plural`（如 `"are"`、`"were"`）。
#[must_use]
pub fn verb(n: impl TryInto<u64>, singular: &'static str, plural: &'static str) -> &'static str {
    if n.try_into().ok() == Some(1) { singular } else { plural }
}

/// 现在的时间 `HH:MM:SS`（本地时间；Windows 取系统时区，其他系统按 UTC）。
#[must_use]
pub fn clock() -> String {
    let (h, m, s) = local_hms();
    format!("{h:02}:{m:02}:{s:02}")
}

#[cfg(windows)]
fn local_hms() -> (u16, u16, u16) {
    // SAFETY: GetLocalTime 只写传进去的结构。
    let t = unsafe {
        let mut t = std::mem::zeroed::<windows_sys::Win32::Foundation::SYSTEMTIME>();
        windows_sys::Win32::System::SystemInformation::GetLocalTime(&raw mut t);
        t
    };
    (t.wHour, t.wMinute, t.wSecond)
}

#[cfg(not(windows))]
fn local_hms() -> (u16, u16, u16) {
    let s = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
    let day = s % 86_400;
    ((day / 3600) as u16, (day / 60 % 60) as u16, (day % 60) as u16)
}

/// 引擎概览的结构化元数据与解析（经 `Game::analyze()` 传递，兼容旧版纯 `(键, 值)` 返回值）。
pub mod overview {
    use super::{Cat, Group, Line, Pair, Pairs, Record, Table, items};
    use crate::task::Level;

    const BADGE: &str = "\x1fbadge";
    const TITLE: &str = "\x1ftitle";
    const SUMMARY: &str = "\x1fsummary";
    const LEVEL: &str = "\x1flevel";
    const TIP: &str = "\x1ftip";
    const WARN: &str = "\x1fwarn";

    /// 从 `Game::analyze()` 解析出的顶栏与概览组元数据（未提供的字段保持 `None`，自动回退默认展示）。
    #[derive(Debug, Clone, Default, PartialEq, Eq)]
    pub struct OverviewMeta {
        /// 顶栏引擎徽章文本（如代际与加密形态；空则回退 `Engine::name()`）。
        pub badge: Option<String>,
        /// 控制台概览组标题（空则回退 `Engine::name()`）。
        pub title: Option<String>,
        /// 控制台概览组右侧摘要（空则回退条目计数）。
        pub summary: Option<String>,
        /// 控制台概览组是否为警告级别。
        pub warn: bool,
        /// 顶栏引擎徽章悬停卡片正文（空则由宿主生成默认说明）。
        pub tip: Option<String>,
    }

    pub fn push_badge(out: &mut Vec<(String, String)>, badge: impl Into<String>) {
        out.push((BADGE.to_owned(), badge.into()));
    }

    pub fn push_title(out: &mut Vec<(String, String)>, title: impl Into<String>) {
        out.push((TITLE.to_owned(), title.into()));
    }

    pub fn push_summary(out: &mut Vec<(String, String)>, summary: impl Into<String>) {
        out.push((SUMMARY.to_owned(), summary.into()));
    }

    pub fn push_warn_level(out: &mut Vec<(String, String)>) {
        out.push((LEVEL.to_owned(), "warn".to_owned()));
    }

    pub fn push_tip(out: &mut Vec<(String, String)>, tip: impl Into<String>) {
        out.push((TIP.to_owned(), tip.into()));
    }

    pub fn push_pair(out: &mut Vec<(String, String)>, key: impl Into<String>, value: impl Into<String>) {
        out.push((key.into(), value.into()));
    }

    pub fn push_warn_pair(out: &mut Vec<(String, String)>, key: impl Into<String>, value: impl Into<String>) {
        out.push((WARN.to_owned(), format!("{}\t{}", key.into(), value.into())));
    }

    pub fn push_table(out: &mut Vec<(String, String)>, table: &Table) {
        let cols: Vec<String> = table.columns.iter().map(|c| if c.right { format!("{}>", c.name) } else { c.name.clone() }).collect();
        out.push((String::new(), format!("\t{}", cols.join("\t"))));
        for row in &table.rows {
            out.push((String::new(), format!("\t{}", row.join("\t"))));
        }
    }

    /// 将引擎 `analyze()` 返回的列表解析为 `(顶栏与概览元数据, 控制台概览组)`。
    #[must_use]
    pub fn parse(engine_name: &str, facts: Vec<(String, String)>) -> (OverviewMeta, Group) {
        let mut meta = OverviewMeta::default();
        let mut blocks: Vec<Record> = Vec::new();
        let mut kv = Pairs::new("");
        let mut table: Option<Table> = None;
        let mut total = 0usize;
        let flush_kv = |kv: &mut Pairs, blocks: &mut Vec<Record>| {
            if !kv.is_empty() {
                blocks.push(std::mem::take(kv).into());
            }
        };
        let flush_table = |table: &mut Option<Table>, blocks: &mut Vec<Record>| {
            if let Some(t) = table.take() {
                blocks.push(t.into());
            }
        };
        for (k, v) in facts {
            match k.as_str() {
                BADGE if !v.is_empty() => meta.badge = Some(v),
                TITLE if !v.is_empty() => meta.title = Some(v),
                SUMMARY if !v.is_empty() => meta.summary = Some(v),
                LEVEL => meta.warn = v == "warn",
                TIP if !v.is_empty() => meta.tip = Some(v),
                WARN => {
                    flush_table(&mut table, &mut blocks);
                    let (key, value) = v.split_once('\t').unwrap_or(("", v.as_str()));
                    kv.rows.push(Pair { key: key.to_owned(), value: value.to_owned(), warn: true, ..Pair::default() });
                    total += 1;
                }
                "" if v.starts_with('\t') => {
                    let cols: Vec<&str> = v[1..].split('\t').collect();
                    if let Some(t) = &mut table {
                        t.row(cols);
                        total += 1;
                    } else {
                        flush_kv(&mut kv, &mut blocks);
                        table = Some(Table::new(&cols));
                    }
                }
                _ => {
                    flush_table(&mut table, &mut blocks);
                    kv.add(k, v);
                    total += 1;
                }
            }
        }
        flush_kv(&mut kv, &mut blocks);
        flush_table(&mut table, &mut blocks);
        let level = if meta.warn { Level::Warn } else { Level::Info };
        let title = meta.title.clone().unwrap_or_else(|| engine_name.to_owned());
        let summary = meta.summary.clone().unwrap_or_else(|| items(total, "项", "facts"));
        let head = Line::new(level, Cat::Overview, title).value(summary);
        let mut group = Group::new(head).all();
        for b in blocks {
            group = group.with(b);
        }
        (meta, group)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_and_units() {
        assert_eq!(
            (count(0u32), count(999u32), count(1806u32), count(18_562u32), count(1_234_567u64)),
            ("0".into(), "999".into(), "1 806".into(), "18 562".into(), "1 234 567".into())
        );
        assert_eq!((size(5), size(1536), size(3 << 20), size(5 << 30)), ("5 B".into(), "1.5 KB".into(), "3.0 MB".into(), "5.0 GB".into()));
        assert_eq!((secs(0.04), secs(2.94), secs(185.0)), ("0.0 s".into(), "2.9 s".into(), "3 min 05 s".into()));
        assert_eq!(hash("7912C4170000000000000000001E228"), "7912C417…1E228");
        assert_eq!(hash("0x1234ABCD"), "0x1234ABCD");
        assert_eq!(ratio(3u32, 2000u32), "3 / 2 000");
        crate::i18n::with_zh(true, || {
            assert_eq!(items(5u32, "份文本", "files"), "5 份文本");
            assert_eq!(items(12u32, "张图", "images"), "12 张图");
            assert_eq!(items(3u32, "项", "items"), "3 项");
            assert_eq!(items(3u32, "成员", "members"), "3 个成员");
            assert_eq!(items(3u32, "个组合", "combinations"), "3 个组合");
        });
    }

    #[test]
    fn english_nouns_follow_the_count() {
        for (p, s) in [
            ("members", "member"),
            ("entries", "entry"),
            ("matches", "match"),
            ("loose files", "loose file"),
            ("boxes", "box"),
            ("data", "data"),
            ("glass", "glass"),
        ] {
            assert_eq!(singular(p), s, "{p}");
        }
        assert_eq!((noun(1u32, "members"), noun(2u32, "members"), noun(0u32, "members")), ("member".into(), "members".into(), "members".into()));
    }

    #[test]
    fn paths() {
        let root = Path::new(r"D:\G\05#Role");
        let work = Path::new(r"D:\G\05#Role\workplace");
        assert_eq!(path(Path::new(r"D:\G\05#Role\workplace\archive\out\data"), &[work, root]), "archive/out/data");
        assert_eq!(path(Path::new(r"D:\G\05#Role\data.xp3"), &[work, root]), "data.xp3");
        assert_eq!(path(work, &[work, root]), "workplace");
        assert_eq!(path(Path::new(r"E:\x"), &[work, root]), r"E:\x");
    }

    #[test]
    fn tables_align_wide_characters() {
        let mut t = Table::new(&["封包", "成员>", "update"]);
        t.row(["data.xp3", "1 806", ""]);
        t.row(["スクリプト", "12", "patch.xp3"]);
        let l = t.lines();
        assert_eq!(l[0], "封包         成员  update");
        assert_eq!(l[1], "data.xp3    1 806");
        assert_eq!(l[2], "スクリプト     12  patch.xp3");
    }

    #[test]
    fn groups_become_rows() {
        let mut t = Table::new(&["项", "原因"]);
        for i in 0..5 {
            t.row([format!("a{i}"), "损坏".into()]);
        }
        let g = Group::new(Line::error(Cat::Failed, "5 项失败")).open().shown(3).with(t);
        let r = rows(&Record::Group(g));
        // 汇总、列名、5 行（后 2 行超出）、“另外 2 个”。
        assert_eq!(r.len(), 8);
        assert!(matches!(&r[0].kind, RowKind::Line { head: true, .. }) && r[0].open && r[0].group.is_none());
        assert!(matches!(&r[1].kind, RowKind::Columns(_)) && !r[1].extra && r[1].depth == 1);
        assert_eq!(r.iter().filter(|x| x.extra).count(), 2);
        assert_eq!(r[7].kind, RowKind::More { n: 2, report: String::new() });
        assert!(r.iter().skip(1).all(|x| x.group == Some(0)));
        assert_eq!(cells_text(&[("a".into(), false), ("12".into(), true)], &[3, 4]), "a      12");
    }

    #[test]
    fn groups_flatten_with_more() {
        let mut t = Table::new(&["项", "原因"]);
        for i in 0..5 {
            t.row([format!("a{i}"), "损坏".into()]);
        }
        let g = Group::new(Line::error(Cat::Failed, "5 项失败")).shown(3).with(t);
        let f = Record::Group(g).flatten();
        // 汇总行 + 列名 + 3 行 + “另外 2 个”。
        assert_eq!(f.len(), 6, "{f:#?}");
        assert!(f[5].2.trim_start().starts_with(&more_text(2, "")));
        let mut kv = Pairs::new("");
        kv.note("加密", "无", "封包头");
        let f = Record::Pairs(kv).flatten();
        assert!(f[0].2.contains(&note_text("封包头")));
    }

    #[test]
    fn verb_singular_and_plural() {
        assert_eq!(verb(0usize, "has", "have"), "have");
        assert_eq!(verb(1usize, "has", "have"), "has");
        assert_eq!(verb(2usize, "has", "have"), "have");
        assert_eq!(verb(1u64, "matches", "match"), "matches");
        assert_eq!(verb(5u64, "matches", "match"), "match");
    }

    #[test]
    fn overview_parses_structured_meta_and_warn_pairs() {
        let mut raw = Vec::new();
        overview::push_badge(&mut raw, "Engine X · Mode");
        overview::push_title(&mut raw, "Engine X");
        overview::push_summary(&mut raw, "Mode · 2 封包");
        overview::push_warn_level(&mut raw);
        overview::push_tip(&mut raw, "Engine X · Mode\n加密：Mode");
        overview::push_pair(&mut raw, "加密", "Mode");
        overview::push_warn_pair(&mut raw, "警告", "bad.arc：校验不匹配");
        let mut t = Table::new(&["封包", "成员>"]);
        t.row(["data.arc", "10"]);
        overview::push_table(&mut raw, &t);

        let (meta, group) = overview::parse("Fallback", raw);
        assert_eq!(meta.badge.as_deref(), Some("Engine X · Mode"));
        assert_eq!(meta.title.as_deref(), Some("Engine X"));
        assert_eq!(meta.summary.as_deref(), Some("Mode · 2 封包"));
        assert!(meta.warn);
        assert_eq!(meta.tip.as_deref(), Some("Engine X · Mode\n加密：Mode"));
        assert_eq!(group.head.level, Level::Warn);
        assert_eq!(group.head.text, "Engine X");
        assert_eq!(group.head.value, "Mode · 2 封包");
        match &group.body[0] {
            Record::Pairs(p) => {
                assert_eq!(p.rows.len(), 2);
                assert!(!p.rows[0].warn);
                assert!(p.rows[1].warn);
                assert_eq!(p.rows[1].key, "警告");
                assert_eq!(p.rows[1].value, "bad.arc：校验不匹配");
            }
            other => panic!("expected Pairs, got {other:?}"),
        }
        assert!(matches!(&group.body[1], Record::Table(tb) if tb.rows.len() == 1));
    }
}
