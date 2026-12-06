//! 长耗时任务上下文：进度上报、协作式取消与单项错误收集。
//!
//! 批量处理条目的库函数接收 `&Task`，在每个条目边界调用 [`Task::check`]（宿主请求停止时返回 [`Cancelled`]）
//! 与 [`Task::advance`]。单项失败经 [`Task::item_failed`] 记录后继续处理其余条目，末尾由调用方调用
//! [`Task::summary`] 统一汇总。所有输出经 [`Task::put`]（[`crate::log`] 记录）发送，使 GUI 控制台与
//! 终端保持一致。

use std::fmt;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Instant;

use serde::{Deserialize, Serialize};

use crate::log::{Cat, Group, Line, Record, Table, count, secs};

/// 宿主请求中止任务的取消哨兵错误；经 `anyhow` 传播并可被 [`is_cancelled`] 识别。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cancelled;

impl fmt::Display for Cancelled {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(crate::tr!("已取消", "cancelled"))
    }
}

impl std::error::Error for Cancelled {}

/// 判断错误链是否由任务取消引起。
#[must_use]
pub fn is_cancelled(err: &anyhow::Error) -> bool {
    err.chain().any(|e| e.is::<Cancelled>())
}

/// 日志行级别。变体顺序与名称属于插件 ABI 契约（仅可追加，不可重排）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Level {
    /// 普通输出行（明细、帮助文本）：无级别色点。
    #[default]
    Plain,
    /// 分节标题 / 任务开始行（灰底）。
    Heading,
    Info,
    Ok,
    Warn,
    Error,
}

/// 任务输出接收端（Sink）。所有方法均有默认实现。
pub trait Sink: Send + Sync {
    /// 结构化控制台记录（单行、折叠组、键值块、表格）。
    fn record(&self, _r: &Record) {}
    /// 开启新进度阶段（总数未知时 `total` 可为 0）。
    fn stage(&self, _title: &str, _total: u64) {}
    /// 进度推进：`done` / `total`。
    fn progress(&self, _done: u64, _total: u64) {}
    /// 当前阶段细节更新（正在处理的对象或实时计数），显示在进度后而非写入日志，进入新阶段时自动清空。
    fn detail(&self, _text: &str) {}
    /// 结束当前阶段并附带结果行（`None` 表示静默结束，仅隐藏进度条）。
    fn end_stage(&self, line: Option<&Line>) {
        if let Some(l) = line {
            self.record(&Record::Line(l.clone()));
        }
    }
    /// 原始机器可读输出（如 `info --toml`）：不加前缀与样式，直接写入 stdout。
    fn stdout(&self, _text: &str) {}
    /// 查询上游是否请求停止（插件内任务由此跟随宿主的取消状态）。
    fn cancelled(&self) -> bool {
        false
    }
}

/// 丢弃所有输出的静默接收端（供测试与内部调用使用）。
#[derive(Debug, Default, Clone, Copy)]
pub struct Silent;

impl Sink for Silent {}

/// 单条失败项记录。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ItemError {
    pub item: String,
    pub error: String,
}

/// 运行中任务的当前状态快照（[`Task::snapshot`]）：阶段、进度与细节。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Progress {
    /// 阶段标题（如 `读封包索引`）；首个阶段前为空。
    pub stage: String,
    /// 当前处理对象或实时计数（如 `evimage.xp3`、`认出 10 821`）。
    pub detail: String,
    pub done: u64,
    /// 总量；0 表示总数未知（不确定进度）。
    pub total: u64,
}

impl Progress {
    /// 完成比例（0.0..=1.0）；总数未知时为 `None`（展示不确定进度）。
    #[must_use]
    pub fn fraction(&self) -> Option<f32> {
        (self.total > 0).then(|| (self.done.min(self.total) as f64 / self.total as f64) as f32)
    }

    /// 是否已有任何阶段或细节上报。
    #[must_use]
    pub fn reported(&self) -> bool {
        !self.stage.is_empty() || !self.detail.is_empty()
    }

    /// 控制台任务行完整格式：`读封包索引 3 / 10 · evimage.xp3`、`分段重组 · sound/`。
    #[must_use]
    pub fn text(&self) -> String {
        let mut head = self.stage.clone();
        if self.total > 0 {
            if !head.is_empty() {
                head.push(' ');
            }
            head.push_str(&crate::log::ratio(self.done.min(self.total), self.total));
        }
        match (head.is_empty(), self.detail.is_empty()) {
            (_, true) => head,
            (true, false) => self.detail.clone(),
            (false, false) => format!("{head} · {}", self.detail),
        }
    }

    /// 栏标题简短格式：`读封包索引 30%`（总数未知时仅显示阶段名）。
    #[must_use]
    pub fn short(&self) -> String {
        match self.fraction() {
            Some(f) => format!("{} {}%", self.stage, (f * 100.).floor() as u32).trim_start().to_owned(),
            None => self.stage.clone(),
        }
    }
}

struct Inner {
    cancel: AtomicBool,
    done: AtomicU64,
    total: AtomicU64,
    /// 经 [`Task::each`] 成功完成的条目数。
    succeeded: AtomicU64,
    stage: Mutex<(String, Instant)>,
    detail: Mutex<String>,
    started: Instant,
    errors: Mutex<Vec<ItemError>>,
    sink: Box<dyn Sink>,
}

/// 共享任务句柄；克隆指向同一任务（GUI 持有一份用于取消与轮询进度）。
#[derive(Clone)]
pub struct Task(Arc<Inner>);

impl fmt::Debug for Task {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Task").field("cancelled", &self.is_cancelled()).field("progress", &self.progress()).finish_non_exhaustive()
    }
}

impl Default for Task {
    fn default() -> Self {
        Self::silent()
    }
}

impl Task {
    #[must_use]
    pub fn new(sink: impl Sink + 'static) -> Self {
        Self(Arc::new(Inner {
            cancel: AtomicBool::new(false),
            done: AtomicU64::new(0),
            total: AtomicU64::new(0),
            succeeded: AtomicU64::new(0),
            stage: Mutex::new((String::new(), Instant::now())),
            detail: Mutex::new(String::new()),
            started: Instant::now(),
            errors: Mutex::new(Vec::new()),
            sink: Box::new(sink),
        }))
    }

    /// 创建静默无输出任务。
    #[must_use]
    pub fn silent() -> Self {
        Self::new(Silent)
    }

    /// 请求任务在下一个条目边界停止。
    pub fn cancel(&self) {
        self.0.cancel.store(true, Ordering::Relaxed);
    }

    #[must_use]
    pub fn is_cancelled(&self) -> bool {
        self.0.cancel.load(Ordering::Relaxed) || self.0.sink.cancelled()
    }

    /// 已请求取消时返回 `Err(Cancelled)`，应在循环或阶段边界调用。
    pub fn check(&self) -> Result<(), Cancelled> {
        if self.is_cancelled() { Err(Cancelled) } else { Ok(()) }
    }

    /// 开始一个新的进度阶段。`title` 说明当前工作内容（封包、目录等），仅显示在进度条旁而不写入日志。
    pub fn stage(&self, title: &str, total: u64) {
        *self.0.stage.lock().unwrap_or_else(PoisonError::into_inner) = (title.to_owned(), Instant::now());
        self.0.detail.lock().unwrap_or_else(PoisonError::into_inner).clear();
        self.0.done.store(0, Ordering::Relaxed);
        self.0.total.store(total, Ordering::Relaxed);
        self.0.sink.stage(title, total);
    }

    /// 总数确定后设置当前阶段总量。
    pub fn set_total(&self, total: u64) {
        self.0.total.store(total, Ordering::Relaxed);
        self.0.sink.progress(self.0.done.load(Ordering::Relaxed), total);
    }

    /// 累加当前阶段总量。
    pub fn add_total(&self, n: u64) {
        let total = self.0.total.fetch_add(n, Ordering::Relaxed) + n;
        self.0.sink.progress(self.0.done.load(Ordering::Relaxed), total);
    }

    /// 将当前阶段进度推进 `n`（条目数或字节数，由阶段自定）。
    pub fn advance(&self, n: u64) {
        let done = self.0.done.fetch_add(n, Ordering::Relaxed) + n;
        self.0.sink.progress(done, self.0.total.load(Ordering::Relaxed));
    }

    /// 直接设置当前阶段进度（供外部汇报同步）。
    pub(crate) fn set_progress(&self, done: u64, total: u64) {
        self.0.done.store(done, Ordering::Relaxed);
        self.0.total.store(total, Ordering::Relaxed);
        self.0.sink.progress(done, total);
    }

    /// 当前阶段开始至今的耗时（秒）。
    fn stage_secs(&self) -> f64 {
        self.0.stage.lock().unwrap_or_else(PoisonError::into_inner).1.elapsed().as_secs_f64()
    }

    /// 结束当前阶段并输出汇总行；若右侧值为空则自动填入本阶段耗时。
    pub fn end(&self, mut line: Line) {
        if line.value.is_empty() {
            line.value = secs(self.stage_secs());
        }
        self.0.sink.end_stage(Some(&line));
    }

    /// 静默结束当前阶段（结果将由后续日志行说明）。
    pub fn end_quiet(&self) {
        self.0.sink.end_stage(None);
    }

    /// 设置当前阶段细节：正在处理的对象（`evimage.xp3`）或实时计数（`认出 10 821`），
    /// 展示在进度之后（控制台任务行、加载中栏头），不记入日志。
    pub fn detail(&self, text: impl Into<String>) {
        let text = text.into();
        self.0.sink.detail(&text);
        *self.0.detail.lock().unwrap_or_else(PoisonError::into_inner) = text;
    }

    /// 返回 `(阶段标题, 已完成, 总量)` 供轮询型宿主使用。
    #[must_use]
    pub fn progress(&self) -> (String, u64, u64) {
        let stage = self.0.stage.lock().unwrap_or_else(PoisonError::into_inner).0.clone();
        (stage, self.0.done.load(Ordering::Relaxed), self.0.total.load(Ordering::Relaxed))
    }

    /// 获取当前运行阶段的完整状态快照。
    #[must_use]
    pub fn snapshot(&self) -> Progress {
        let (stage, done, total) = self.progress();
        let detail = self.0.detail.lock().unwrap_or_else(PoisonError::into_inner).clone();
        Progress { stage, detail, done, total }
    }

    /// 任务创建至今的总耗时（秒）。
    #[must_use]
    pub fn secs(&self) -> f64 {
        self.0.started.elapsed().as_secs_f64()
    }

    /// 输出一条结构化记录。
    pub fn put(&self, r: impl Into<Record>) {
        self.0.sink.record(&r.into());
    }

    /// 输出原始机器可读文本（CLI 不加日志前缀与着色，直出 stdout）。
    pub fn stdout(&self, text: impl AsRef<str>) {
        self.0.sink.stdout(text.as_ref());
    }

    /// 输出命令总计行（灰底）；若右侧值为空则自动填入任务总耗时。
    pub fn total(&self, mut line: Line) {
        if line.value.is_empty() {
            line.value = secs(self.secs());
        }
        self.put(line.total());
    }

    /// 输出一行普通文本。
    pub fn line(&self, text: &str) {
        self.put(Line::plain(text));
    }

    /// 将多行文本（帮助、用法）逐行作为普通行输出。
    pub fn lines(&self, text: &str) {
        text.lines().for_each(|l| self.line(l));
    }

    pub fn heading(&self, text: &str) {
        self.put(Line { level: Level::Heading, text: text.to_owned(), ..Line::default() });
    }

    pub fn info(&self, cat: Cat, text: impl Into<String>) {
        self.put(Line::info(cat, text));
    }

    pub fn ok(&self, cat: Cat, text: impl Into<String>) {
        self.put(Line::ok(cat, text));
    }

    pub fn warn(&self, cat: Cat, text: impl Into<String>) {
        self.put(Line::warn(cat, text));
    }

    pub fn error(&self, cat: Cat, text: impl Into<String>) {
        self.put(Line::error(cat, text));
    }

    /// 输出带计数的告警行，并在其下折叠展示明细列表。
    pub fn warn_list<S: AsRef<str>>(&self, cat: Cat, text: impl Into<String>, items: &[S]) {
        self.put(Group::new(Line::warn(cat, text)).list(items));
    }

    /// 记录单项失败并继续执行；若错误为取消则直接返回 `Err` 中断。
    pub fn item_failed(&self, item: impl fmt::Display, err: &anyhow::Error) -> Result<(), Cancelled> {
        if is_cancelled(err) {
            return Err(Cancelled);
        }
        let error = format!("{err:#}");
        let item = item.to_string();
        self.0.errors.lock().unwrap_or_else(PoisonError::into_inner).push(ItemError { item, error });
        Ok(())
    }

    /// 对单个条目执行 `f`：普通错误记录后继续，取消错误直接返回 `Err`。
    pub fn each<T>(&self, item: impl fmt::Display, f: impl FnOnce() -> anyhow::Result<T>) -> Result<Option<T>, Cancelled> {
        self.check()?;
        match f() {
            Ok(v) => {
                self.0.succeeded.fetch_add(1, Ordering::Relaxed);
                Ok(Some(v))
            }
            Err(e) => self.item_failed(item, &e).map(|()| None),
        }
    }

    /// 累加 [`Task::each`] 之外成功完成的条目数（供失败汇总中的“其余 N 项完成”使用）。
    pub fn succeeded(&self, n: u64) {
        self.0.succeeded.fetch_add(n, Ordering::Relaxed);
    }

    /// 并入外部收集的单项失败列表。
    pub(crate) fn add_errors(&self, list: Vec<ItemError>) {
        self.0.errors.lock().unwrap_or_else(PoisonError::into_inner).extend(list);
    }

    /// 获取当前已收集但尚未经 [`Task::summary`] 上报的失败列表。
    #[must_use]
    pub fn errors(&self) -> Vec<ItemError> {
        self.0.errors.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    /// 将收集到的失败项合并为单个折叠组上报（“2 项失败，其余 1 806 项完成”，展开为 `项 | 原因`），
    /// 若存在失败则返回错误。上报后清空列表，确保重复调用（宿主在任务末尾会兜底调用）不重复输出。
    pub fn summary(&self) -> anyhow::Result<()> {
        let errors = std::mem::take(&mut *self.0.errors.lock().unwrap_or_else(PoisonError::into_inner));
        if errors.is_empty() {
            return Ok(());
        }
        let ok = self.0.succeeded.load(Ordering::Relaxed);
        let n = errors.len();
        let text = if ok > 0 {
            crate::trf!("{} 项失败，其余 {} 项完成", "{} failed, the other {} done", count(n), count(ok))
        } else {
            crate::trf!("{} 项失败", "{} failed", count(n))
        };
        let mut table = Table::new(&[crate::tr!("项", "Item"), crate::tr!("原因", "Reason")]);
        for e in &errors {
            table.row([e.item.clone(), e.error.clone()]);
        }
        self.put(Group::new(Line::error(Cat::Failed, text.clone())).open().with(table));
        anyhow::bail!("{text}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Default)]
    struct Keep(Mutex<Vec<Record>>);

    struct ToKeep(Arc<Keep>);

    impl Sink for ToKeep {
        fn record(&self, r: &Record) {
            self.0.0.lock().unwrap_or_else(PoisonError::into_inner).push(r.clone());
        }
    }

    fn kept(k: &Keep) -> Vec<Record> {
        k.0.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    #[test]
    fn cancel_and_collect() {
        let keep = Arc::new(Keep::default());
        let t = Task::new(ToKeep(keep.clone()));
        let r = t.each("a", || anyhow::Ok(1));
        assert_eq!(r, Ok(Some(1)));
        assert_eq!(t.each("b", || -> anyhow::Result<()> { anyhow::bail!("broken") }), Ok(None));
        assert_eq!(t.errors().len(), 1);
        t.cancel();
        assert_eq!(t.each("c", || anyhow::Ok(())), Err(Cancelled));
        let e = anyhow::Error::from(Cancelled).context("outer");
        assert!(is_cancelled(&e));
        assert!(t.summary().is_err());
        // 仅上报一次，二次调用应无残留错误。
        assert!(t.summary().is_ok());
        let got = kept(&keep);
        assert_eq!(got.len(), 1);
        let Some(Record::Group(g)) = got.first() else { panic!("{got:?}") };
        assert_eq!((g.items(), g.head.level), (1, Level::Error));
    }

    #[test]
    fn stage_lines() {
        let keep = Arc::new(Keep::default());
        let t = Task::new(ToKeep(keep.clone()));
        t.stage("data.xp3", 3);
        t.end(Line::ok(Cat::Unpack, "x"));
        t.end_quiet();
        let got = kept(&keep);
        assert_eq!(got.len(), 1);
        let Some(Record::Line(a)) = got.first() else { panic!() };
        assert!(a.value.ends_with(" s"));
    }

    /// 进度：阶段、计数、细节，一个新阶段清掉上一段的细节；不知道总数的是不确定的进度。
    #[test]
    fn progress_snapshot() {
        let t = Task::silent();
        assert!(!t.snapshot().reported());
        t.stage("读封包索引", 10);
        t.advance(3);
        t.detail("evimage.xp3");
        let p = t.snapshot();
        assert_eq!(p.text(), "读封包索引 3 / 10 · evimage.xp3");
        assert_eq!(p.short(), "读封包索引 30%");
        assert_eq!(p.fraction(), Some(0.3));
        t.stage("分段重组", 0);
        let p = t.snapshot();
        assert_eq!((p.text(), p.short(), p.fraction()), ("分段重组".to_owned(), "分段重组".to_owned(), None));
        t.detail("认出 10 821");
        assert_eq!(t.snapshot().text(), "分段重组 · 认出 10 821");
        // 超过总数的不会显示成超过 100%。
        t.stage("找文件名 · 已读", 2);
        t.advance(5);
        assert_eq!((t.snapshot().short(), t.snapshot().text()), ("找文件名 · 已读 100%".to_owned(), "找文件名 · 已读 2 / 2".to_owned()));
    }

    /// 细节也交给 sink（插件里的任务把它转给宿主）。
    #[test]
    fn detail_reaches_the_sink() {
        struct Details(Mutex<Vec<String>>);
        impl Sink for Details {
            fn detail(&self, text: &str) {
                self.0.lock().unwrap_or_else(PoisonError::into_inner).push(text.to_owned());
            }
        }
        struct Fwd(Arc<Details>);
        impl Sink for Fwd {
            fn detail(&self, text: &str) {
                self.0.detail(text);
            }
        }
        let d = Arc::new(Details(Mutex::new(Vec::new())));
        let t = Task::new(Fwd(d.clone()));
        t.detail("a");
        t.detail("b");
        assert_eq!(*d.0.lock().unwrap_or_else(PoisonError::into_inner), ["a", "b"]);
    }

    #[test]
    fn record_flatten_produces_plain_lines() {
        struct Flat(Mutex<Vec<String>>);
        impl Sink for Flat {
            fn record(&self, r: &Record) {
                let mut g = self.0.lock().unwrap_or_else(PoisonError::into_inner);
                for (_, title, text) in r.flatten() {
                    g.push(format!("{title}|{text}"));
                }
            }
        }
        let mut t = Table::new(&["a", "b>"]);
        t.row(["x", "1"]);
        let lines = Arc::new(Flat(Mutex::new(Vec::new())));
        struct Fwd(Arc<Flat>);
        impl Sink for Fwd {
            fn record(&self, r: &Record) {
                self.0.record(r);
            }
        }
        let task = Task::new(Fwd(lines.clone()));
        task.put(Group::new(Line::info(Cat::Read, "读取 1 个封包").value("1 作")).with(t));
        let got = lines.0.lock().unwrap_or_else(PoisonError::into_inner).clone();
        assert_eq!(got.len(), 3, "{got:?}");
        assert!(got[0].ends_with("读取 1 个封包 · 1 作"));
    }
}
