//! 每次运行的诊断日志：写入可执行文件同目录的 logs/*.txt。
//! 文件写入在独立线程完成，任务与界面线程只向通道发送记录。

use std::fs::{self, File, OpenOptions};
use std::io::{self, BufWriter, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Mutex, OnceLock, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use crate::log::{Record, RowKind, cells_text, more_text, note_text, rows};

const MAX_BYTES: usize = 16 * 1024 * 1024;
static INIT_LOCK: Mutex<()> = Mutex::new(());
static LOGGER: OnceLock<Logger> = OnceLock::new();
static NEXT_TASK: AtomicU64 = AtomicU64::new(1);

struct Logger {
    path: PathBuf,
    tx: Sender<Message>,
}

enum Message {
    Text(String),
    Record(Record),
    Finish(Sender<()>),
}

/// 创建本次运行的 UTF-8 文本日志；重复调用返回同一文件路径。
pub fn init() -> io::Result<PathBuf> {
    let _guard = INIT_LOCK.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(log) = LOGGER.get() {
        return Ok(log.path.clone());
    }
    let exe = std::env::current_exe()?;
    let dir = exe.parent().ok_or_else(|| io::Error::other("executable has no parent directory"))?.join("logs");
    fs::create_dir_all(&dir)?;
    let name = timestamp().chars().filter(char::is_ascii_digit).collect::<String>();
    let pid = std::process::id();
    let (path, file) = (0..100)
        .find_map(|n| {
            let suffix = if n == 0 { String::new() } else { format!("-{n}") };
            let path = dir.join(format!("vnab-{name}-{pid}{suffix}.txt"));
            match OpenOptions::new().write(true).create_new(true).open(&path) {
                Ok(file) => Some(Ok((path, file))),
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => None,
                Err(e) => Some(Err(e)),
            }
        })
        .unwrap_or_else(|| Err(io::Error::new(io::ErrorKind::AlreadyExists, "too many logs for this run")))?;
    let (tx, rx) = mpsc::channel();
    thread::Builder::new().name("vnab-log".to_owned()).spawn(move || writer(file, rx))?;
    LOGGER.set(Logger { path: path.clone(), tx }).map_err(|_| io::Error::other("log already initialized"))?;
    message(format!("vnab {} · PID {pid}", env!("CARGO_PKG_VERSION")));
    Ok(path)
}

/// 追加一条诊断文字；未初始化时不影响程序运行。
pub fn message(text: impl Into<String>) {
    if let Some(log) = LOGGER.get() {
        let _ = log.tx.send(Message::Text(text.into()));
    }
}

/// 追加界面或终端控制台的一条结构化记录。
pub fn record(record: &Record) {
    if let Some(log) = LOGGER.get() {
        let _ = log.tx.send(Message::Record(record.clone()));
    }
}

/// 等待已提交记录落盘，供程序正常退出时调用。
pub fn finish() {
    if let Some(log) = LOGGER.get() {
        let (tx, rx) = mpsc::channel();
        if log.tx.send(Message::Finish(tx)).is_ok() {
            let _ = rx.recv_timeout(Duration::from_secs(3));
        }
    }
}

fn writer(file: File, rx: Receiver<Message>) {
    let mut out = BufWriter::new(file);
    let mut bytes = 0usize;
    for event in rx {
        match event {
            Message::Text(text) => write_text(&mut out, &mut bytes, "TRACE", &text),
            Message::Record(record) => {
                if bytes >= MAX_BYTES {
                    continue;
                }
                for row in rows(&record).into_iter().filter(|row| !row.extra) {
                    let indent = "  ".repeat(usize::from(row.depth));
                    let (level, body) = match row.kind {
                        RowKind::Line { line, .. } => (format!("{:?}", line.level).to_uppercase(), line.plain_text()),
                        RowKind::Title(title) => ("DATA".to_owned(), title),
                        RowKind::Columns(c) | RowKind::Cells(c) => ("DATA".to_owned(), cells_text(&c, &row.widths)),
                        RowKind::Pair(pair) => {
                            let note = if pair.note.is_empty() { String::new() } else { format!("  {}", note_text(&pair.note)) };
                            ("DATA".to_owned(), format!("{}  {}{note}", pair.key, pair.value))
                        }
                        RowKind::More { n, report } => ("DATA".to_owned(), more_text(n, &report)),
                    };
                    write_text(&mut out, &mut bytes, &level, &format!("{indent}{body}"));
                }
            }
            Message::Finish(done) => {
                let _ = out.flush();
                let _ = done.send(());
                break;
            }
        }
        let _ = out.flush();
    }
}

fn write_text(out: &mut BufWriter<File>, bytes: &mut usize, level: &str, text: &str) {
    if *bytes >= MAX_BYTES {
        return;
    }
    for part in text.lines() {
        let line = format!("{} [{level}] {part}\n", timestamp());
        if (*bytes).saturating_add(line.len()) > MAX_BYTES {
            let marker = format!("{} [WARN] 本次运行日志达到 16 MiB，后续记录已省略\n", timestamp());
            let _ = out.write_all(marker.as_bytes());
            *bytes = MAX_BYTES;
            break;
        }
        if out.write_all(line.as_bytes()).is_err() {
            *bytes = MAX_BYTES;
            break;
        }
        *bytes += line.len();
    }
}

#[cfg(windows)]
fn timestamp() -> String {
    // SAFETY: GetLocalTime 只写传入的 SYSTEMTIME 结构。
    unsafe {
        let mut t = std::mem::zeroed::<windows_sys::Win32::Foundation::SYSTEMTIME>();
        windows_sys::Win32::System::SystemInformation::GetLocalTime(&raw mut t);
        format!("{:04}-{:02}-{:02} {:02}:{:02}:{:02}.{:03}", t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond, t.wMilliseconds)
    }
}

#[cfg(not(windows))]
fn timestamp() -> String {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
    format!("unix-{}.{:03}", now.as_secs(), now.subsec_millis())
}

struct Stage {
    title: String,
    started: Instant,
    reported: Instant,
    detail: String,
}

/// 单个任务的阶段计时，不在每次成员进度更新时写磁盘。
pub struct TaskTrace {
    id: u64,
    stage: Mutex<Option<Stage>>,
}

impl Default for TaskTrace {
    fn default() -> Self {
        Self::new()
    }
}

impl TaskTrace {
    #[must_use]
    pub fn new() -> Self {
        Self { id: NEXT_TASK.fetch_add(1, Ordering::Relaxed), stage: Mutex::new(None) }
    }

    pub fn stage(&self, title: &str, total: u64) {
        let mut guard = self.stage.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(previous) = guard.take() {
            message(format!("任务 {} · {} 完成，耗时 {:.3} 秒", self.id, previous.title, previous.started.elapsed().as_secs_f64()));
        }
        let now = Instant::now();
        *guard = Some(Stage { title: title.to_owned(), started: now, reported: now, detail: String::new() });
        message(format!("任务 {} · 开始 {}，总量 {total}", self.id, title));
    }

    pub fn detail(&self, text: &str) {
        let mut guard = self.stage.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(stage) = guard.as_mut() {
            stage.detail.clear();
            stage.detail.push_str(text);
            if stage.reported.elapsed() >= Duration::from_secs(10) {
                stage.reported = Instant::now();
                message(format!("任务 {} · {} 运行 {:.1} 秒 · {}", self.id, stage.title, stage.started.elapsed().as_secs_f64(), stage.detail));
            }
        }
    }

    pub fn progress(&self, done: u64, total: u64) {
        if done != total && (total == 0 || total > 256) && !done.is_multiple_of(256) {
            return;
        }
        let mut guard = self.stage.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(stage) = guard.as_mut()
            && stage.reported.elapsed() >= Duration::from_secs(10)
        {
            stage.reported = Instant::now();
            message(format!("任务 {} · {} {done}/{total} · {}", self.id, stage.title, stage.detail));
        }
    }

    pub fn end(&self) {
        if let Some(stage) = self.stage.lock().unwrap_or_else(PoisonError::into_inner).take() {
            message(format!("任务 {} · {} 完成，耗时 {:.3} 秒", self.id, stage.title, stage.started.elapsed().as_secs_f64()));
        }
    }
}

impl Drop for TaskTrace {
    fn drop(&mut self) {
        if let Some(stage) = self.stage.lock().unwrap_or_else(PoisonError::into_inner).take() {
            message(format!("任务 {} · {} 中断，耗时 {:.3} 秒", self.id, stage.title, stage.started.elapsed().as_secs_f64()));
        }
    }
}
