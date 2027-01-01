//! 预览解码与缓存：2 个 `vnab-decode` 主工作线程响应用户点击（避免已取消的慢解码阻塞后续请求），
//! 1 个低优先级 `vnab-prefetch` 线程预取相邻项，配合共享 LRU 内存缓存（按可用内存钳制在 128–384 MiB）。
//!
//! 新预览请求会覆盖排队中的旧请求并立即取消在途解码（长按方向键不会堆积任务；主解码活跃期间暂停预取）。
//! 解码过程中的 panic 会被捕获为错误，避免预览永久停留在“加载中…”。

use std::collections::VecDeque;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Condvar, Mutex, PoisonError};

use vnab_core::Task;
use vnab_core::browse::{Body, EngineSettings, Item, Loc};
use vnab_core::engine::Game;

use crate::app::{Event, Loaded};

/// 单次预览解码任务。
pub struct Job {
    /// 预览请求序号；0 表示预取任务（仅填充缓存）。
    pub req: u64,
    pub loc: Loc,
    /// 列表项元数据（用于在非 UI 线程查询插件接口的 `export_actions` / `import_actions`）。
    pub item: Option<Item>,
    pub game: Option<Arc<dyn Game>>,
    pub settings: EngineSettings,
    /// 频谱图频率坐标轴模式。
    pub scale: vnab_media::audio::Scale,
    pub task: Task,
}

impl Job {
    fn key(&self) -> String {
        format!("{}|{:?}", cache_key(&self.loc, &self.settings), self.scale)
    }
}

fn cache_key(loc: &Loc, settings: &EngineSettings) -> String {
    format!("{}|{settings}", loc.cache_key())
}

/// 带字节预算上限的 LRU 缓存。
pub struct Lru<T> {
    entries: VecDeque<(String, T, usize)>,
    total: usize,
    budget: usize,
}

impl<T: Clone> Lru<T> {
    #[must_use]
    pub fn new(budget: usize) -> Self {
        Self { entries: VecDeque::new(), total: 0, budget }
    }

    /// 查询条目并将其提升为最近使用。
    pub fn get(&mut self, key: &str) -> Option<T> {
        let i = self.entries.iter().position(|(k, _, _)| k == key)?;
        let e = self.entries.remove(i)?;
        let v = e.1.clone();
        self.entries.push_back(e);
        Some(v)
    }

    #[must_use]
    pub fn contains(&self, key: &str) -> bool {
        self.entries.iter().any(|(k, _, _)| k == key)
    }

    /// 插入条目；单条体积超过预算 3/4 时不缓存。
    pub fn put(&mut self, key: String, v: T, size: usize) {
        if let Some(i) = self.entries.iter().position(|(k, _, _)| *k == key)
            && let Some((_, _, s)) = self.entries.remove(i)
        {
            self.total -= s;
        }
        if size > (self.budget * 3) / 4 {
            return;
        }
        self.entries.push_back((key, v, size));
        self.total += size;
        while self.total > self.budget {
            let Some((_, _, s)) = self.entries.pop_front() else { break };
            self.total -= s;
        }
    }

    pub fn clear(&mut self) {
        self.entries.clear();
        self.total = 0;
    }

    #[cfg(test)]
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }
}

/// 估算已解码预览占用的近似内存字节数。
fn weight(l: &Loaded) -> usize {
    let c = &l.content;
    let body = match &c.body {
        // 已解码像素帧加上 GPU 侧纹理副本。
        Body::Image(f) => f.iter().map(|f| f.pixels.len() + f.width as usize * f.height as usize * 4).sum(),
        Body::Animation { frames, anim } => {
            frames.iter().map(|f| f.pixels.len() + f.width as usize * f.height as usize * 4).sum::<usize>()
                + anim.audio.as_ref().map_or(0, |a| a.channels.iter().map(|ch| ch.len() * 4).sum())
        }
        Body::Layered(l) => l.composite.pixels.len() * 2,
        Body::Audio(a) => a.channels.iter().map(|c| c.len() * 4).sum(),
        Body::Text { lines, .. } => lines.iter().map(|l| l.len() + 32).sum::<usize>() * 3,
        // 下方已计入 `c.bytes`，此处仅按 `l.bytes` 计一次，近似模型与纹理内存而避免 4× 虚高。
        Body::Live2d(l) => l.bytes.len(),
        Body::Mesh(m) => m.byte_size(),
        Body::Video(_) | Body::Info(_) => 0,
    };
    c.bytes.len() + body + 4096
}

/// 计算缓存预算：取可用物理内存的 1/16 并钳制在 128–384 MiB，确保大型 `.l2d` 模型与 4K 图像可驻留缓存。
fn budget() -> usize {
    const MB: usize = 1 << 20;
    #[cfg(windows)]
    {
        use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
        let mut m = MEMORYSTATUSEX { dwLength: u32::try_from(std::mem::size_of::<MEMORYSTATUSEX>()).unwrap_or(64), ..Default::default() };
        // SAFETY: `m` is a properly sized, writable struct with dwLength set.
        if unsafe { GlobalMemoryStatusEx(&raw mut m) } != 0 {
            return usize::try_from(m.ullAvailPhys / 16).unwrap_or(256 * MB).clamp(128 * MB, 384 * MB);
        }
    }
    192 * MB
}

/// 主解码线程数，防止取消较慢的解码任务阻塞用户下一次点击。
const MAIN_WORKERS: usize = 2;

struct State {
    main: Option<Job>,
    /// 正在运行的用户预览解码任务 `(slot_id, task)`（新请求到达时立即全部取消）。
    active_main: Vec<(u64, Task)>,
    /// 单调递增槽位号，用于标识每次活跃的主解码执行。
    next_slot: u64,
    /// 已提交的最大用户请求号；过期结果既不入缓存也不派发给 UI。
    latest_req: u64,
    prefetch: VecDeque<Job>,
    /// 正在运行的后台预取任务（用户发起点击时立即取消）。
    active_prefetch: Option<Task>,
    cache: Lru<Loaded>,
    /// 每次调用 [`Decoder::clear`] 时递增；旧代数启动的解码结果不写入缓存。
    generation: u64,
    quit: bool,
}

impl State {
    fn cancel_main_and_prefetch(&mut self) {
        for (_, running) in &self.active_main {
            running.cancel();
        }
        if let Some(running_pre) = &self.active_prefetch {
            running_pre.cancel();
        }
        if let Some(old) = self.main.take() {
            old.task.cancel();
        }
    }

    fn can_prefetch(&self) -> bool {
        self.main.is_none() && self.active_main.is_empty() && !self.prefetch.is_empty()
    }
}

struct Shared {
    state: Mutex<State>,
    main_cv: Condvar,
    prefetch_cv: Condvar,
}

/// 解码与预取工作线程池及其共享 LRU 缓存。
pub struct Decoder {
    shared: Arc<Shared>,
}

impl Decoder {
    pub fn new(tx: Sender<Event>) -> Self {
        let shared = Arc::new(Shared {
            state: Mutex::new(State {
                main: None,
                active_main: Vec::with_capacity(MAIN_WORKERS),
                next_slot: 0,
                latest_req: 0,
                prefetch: VecDeque::new(),
                active_prefetch: None,
                cache: Lru::new(budget()),
                generation: 0,
                quit: false,
            }),
            main_cv: Condvar::new(),
            prefetch_cv: Condvar::new(),
        });
        for i in 0..MAIN_WORKERS {
            let s_main = shared.clone();
            let tx_main = tx.clone();
            if let Err(err) = std::thread::Builder::new().name(format!("vnab-decode-{}", i + 1)).spawn(move || main_worker(&s_main, &tx_main)) {
                let _ = tx.send(Event::Log(vnab_core::log::Record::Line(vnab_core::log::Line::error(
                    vnab_core::log::Cat::Task,
                    trf!("无法启动解码工作线程 #{}：{err}", "Failed to spawn decode worker #{}: {err}", i + 1),
                ))));
            }
        }
        let s_pre = shared.clone();
        if let Err(err) = std::thread::Builder::new().name("vnab-prefetch".into()).spawn(move || prefetch_worker(&s_pre)) {
            let _ = tx.send(Event::Log(vnab_core::log::Record::Line(vnab_core::log::Line::warn(
                vnab_core::log::Cat::Task,
                trf!("无法启动后台预取线程：{err}", "Failed to spawn prefetch thread: {err}"),
            ))));
        }
        Self { shared }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.shared.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// 请求预览：命中缓存时立即返回；否则立刻取消在途主解码、预取与排队请求，解码结果经 [`Event::Loaded`] 回传。
    pub fn request(&self, job: Job) -> Option<Loaded> {
        let key = job.key();
        let mut st = self.lock();
        st.latest_req = st.latest_req.max(job.req);
        if let Some(l) = st.cache.get(&key) {
            st.cancel_main_and_prefetch();
            return Some(l);
        }
        for (_, running) in &st.active_main {
            running.cancel();
        }
        if let Some(running_pre) = &st.active_prefetch {
            running_pre.cancel();
        }
        if let Some(old) = st.main.replace(job) {
            old.task.cancel();
        }
        drop(st);
        self.shared.main_cv.notify_one();
        None
    }

    /// 取消所有在途与排队中的主解码和预取任务，但保留现有缓存。
    pub fn cancel_active(&self) {
        let mut st = self.lock();
        st.cancel_main_and_prefetch();
        st.prefetch.clear();
    }

    /// 替换后台预取队列（已命中缓存的项直接跳过）。
    pub fn prefetch(&self, jobs: Vec<Job>) {
        let mut st = self.lock();
        if let Some(running_pre) = &st.active_prefetch {
            running_pre.cancel();
        }
        let fresh: VecDeque<Job> = jobs.into_iter().filter(|j| !crate::vfs::mounted(&j.loc) && !st.cache.contains(&j.key())).collect();
        st.prefetch = fresh;
        let wake = st.can_prefetch();
        drop(st);
        if wake {
            self.shared.prefetch_cv.notify_one();
        }
    }

    /// 清空全部已解码预览缓存（用于设置、语言或磁盘文件变化时）。
    pub fn clear(&self) {
        let mut st = self.lock();
        st.cancel_main_and_prefetch();
        st.cache.clear();
        st.prefetch.clear();
        st.generation += 1;
    }
}

impl Drop for Decoder {
    fn drop(&mut self) {
        let mut st = self.lock();
        st.cancel_main_and_prefetch();
        st.prefetch.clear();
        st.quit = true;
        drop(st);
        self.shared.main_cv.notify_all();
        self.shared.prefetch_cv.notify_all();
    }
}

/// 执行解码并将 panic 捕获转为错误返回。
pub fn decode_guarded(job: &Job) -> Result<Loaded, String> {
    match catch_unwind(AssertUnwindSafe(|| crate::app::decode(&job.loc, job.item.as_ref(), job.game.as_ref(), &job.settings, job.scale, &job.task))) {
        Ok(r) => r.map_err(|e| format!("{e:#}")),
        Err(p) => {
            let msg = p.downcast_ref::<&str>().map(|s| (*s).to_owned()).or_else(|| p.downcast_ref::<String>().cloned()).unwrap_or_default();
            Err(trf!("解码时发生内部错误：{msg}", "Internal error while decoding: {msg}"))
        }
    }
}

fn main_worker(shared: &Shared, tx: &Sender<Event>) {
    loop {
        let (job, slot, generation) = {
            let mut st = shared.state.lock().unwrap_or_else(PoisonError::into_inner);
            loop {
                if st.quit {
                    return;
                }
                if let Some(j) = st.main.take() {
                    if j.task.is_cancelled() || (j.req != 0 && j.req < st.latest_req) {
                        if st.can_prefetch() {
                            shared.prefetch_cv.notify_one();
                        }
                        continue;
                    }
                    st.next_slot += 1;
                    let slot = st.next_slot;
                    st.active_main.push((slot, j.task.clone()));
                    break (j, slot, st.generation);
                }
                st = shared.main_cv.wait(st).unwrap_or_else(PoisonError::into_inner);
            }
        };
        let key = job.key();
        let result = decode_guarded(&job);
        let (stale, wake_prefetch) = {
            let mut st = shared.state.lock().unwrap_or_else(PoisonError::into_inner);
            st.active_main.retain(|(id, _)| *id != slot);
            let stale = st.generation != generation || job.task.is_cancelled() || (job.req != 0 && job.req < st.latest_req);
            // Loaded retains its Loc. A mounted Loc owns a tree and possibly
            // gigabytes of private scratch files not counted by the preview LRU.
            if let Ok(l) = &result
                && !crate::vfs::mounted(&job.loc)
                && !stale
            {
                let w = weight(l);
                st.cache.put(key, l.clone(), w);
            }
            (stale, st.can_prefetch())
        };
        if wake_prefetch {
            shared.prefetch_cv.notify_one();
        }
        if !stale && job.req != 0 && tx.send(Event::Loaded { req: job.req, result: result.map(Box::new) }).is_err() {
            return;
        }
    }
}

fn prefetch_worker(shared: &Shared) {
    loop {
        let (job, generation, key) = {
            let mut st = shared.state.lock().unwrap_or_else(PoisonError::into_inner);
            loop {
                if st.quit {
                    return;
                }
                if st.main.is_none()
                    && st.active_main.is_empty()
                    && let Some(j) = st.prefetch.pop_front()
                {
                    let key = j.key();
                    if st.cache.contains(&key) {
                        continue;
                    }
                    st.active_prefetch = Some(j.task.clone());
                    break (j, st.generation, key);
                }
                st = shared.prefetch_cv.wait(st).unwrap_or_else(PoisonError::into_inner);
            }
        };
        let result = decode_guarded(&job);
        let mut st = shared.state.lock().unwrap_or_else(PoisonError::into_inner);
        st.active_prefetch = None;
        if let Ok(l) = &result
            && st.generation == generation
            && !job.task.is_cancelled()
        {
            let w = weight(l);
            st.cache.put(key, l.clone(), w);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::any::Any;
    use std::path::PathBuf;
    use std::sync::mpsc::channel;
    use std::time::Duration;
    use vnab_core::browse::{EngineLoc, EngineSettings, Loc};

    struct BlockingLoc {
        key: String,
        started: Mutex<Option<Sender<()>>>,
        release: Arc<(Mutex<bool>, Condvar)>,
    }

    impl EngineLoc for BlockingLoc {
        fn key(&self) -> String {
            self.key.clone()
        }
        fn name(&self) -> String {
            self.key.clone()
        }
        fn file_name(&self) -> String {
            "slow.txt".to_owned()
        }
        fn is_container(&self) -> bool {
            false
        }
        fn game_root(&self) -> Option<PathBuf> {
            None
        }
        fn read(&self) -> anyhow::Result<Vec<u8>> {
            if let Ok(mut tx) = self.started.lock()
                && let Some(tx) = tx.take()
            {
                let _ = tx.send(());
            }
            let mut released = self.release.0.lock().unwrap_or_else(PoisonError::into_inner);
            while !*released {
                released = self.release.1.wait(released).unwrap_or_else(PoisonError::into_inner);
            }
            Ok(b"slow-result".to_vec())
        }
        fn as_any(&self) -> &dyn Any {
            self
        }
    }

    struct FastLoc {
        key: String,
        data: Vec<u8>,
    }

    impl EngineLoc for FastLoc {
        fn key(&self) -> String {
            self.key.clone()
        }
        fn name(&self) -> String {
            self.key.clone()
        }
        fn file_name(&self) -> String {
            "fast.txt".to_owned()
        }
        fn is_container(&self) -> bool {
            false
        }
        fn game_root(&self) -> Option<PathBuf> {
            None
        }
        fn read(&self) -> anyhow::Result<Vec<u8>> {
            Ok(self.data.clone())
        }
        fn as_any(&self) -> &dyn Any {
            self
        }
    }

    fn make_job(req: u64, loc: Loc, task: Task) -> Job {
        Job { req, loc, item: None, game: None, settings: EngineSettings::default(), scale: vnab_media::audio::Scale::Log, task }
    }

    #[test]
    fn lru_evicts_oldest_and_refreshes_on_get() {
        let mut c = Lru::new(100);
        c.put("a".into(), 1, 30);
        c.put("b".into(), 2, 30);
        c.put("c".into(), 3, 30);
        assert_eq!(c.get("a"), Some(1));
        c.put("d".into(), 4, 30);
        assert!(c.contains("a") && !c.contains("b"), "b was the least recently used");
        c.put("huge".into(), 5, 80);
        assert!(!c.contains("huge"), "larger than 3/4 of the budget");
        c.put("big".into(), 5, 60);
        assert!(c.contains("big"), "within 3/4 of the budget stays cached");
        c.put("a".into(), 6, 10);
        assert_eq!(c.get("a"), Some(6));
        c.clear();
        assert_eq!(c.len(), 0);
    }

    #[test]
    fn second_worker_avoids_head_of_line_blocking_and_discards_stale() {
        let (tx, rx) = channel();
        let decoder = Decoder::new(tx);
        let (started_tx, started_rx) = channel();
        let release = Arc::new((Mutex::new(false), Condvar::new()));
        let slow_loc = Loc::Engine(Arc::new(BlockingLoc { key: "slow-1".into(), started: Mutex::new(Some(started_tx)), release: release.clone() }));
        let fast_loc = Loc::Engine(Arc::new(FastLoc { key: "fast-2".into(), data: b"hello".to_vec() }));

        let task1 = Task::silent();
        let slow_job = make_job(1, slow_loc, task1.clone());
        let slow_key = slow_job.key();
        assert!(decoder.request(slow_job).is_none());
        assert!(started_rx.recv_timeout(Duration::from_secs(3)).is_ok(), "worker 1 should start slow job");

        // 主解码任务运行期间，预取必须保持暂停。
        assert!(!decoder.lock().can_prefetch());

        // 工作线程 1 仍阻塞在 `BlockingLoc::read()` 时，第二次用户点击到达。
        let task2 = Task::silent();
        let fast_job = make_job(2, fast_loc.clone(), task2);
        assert!(decoder.request(fast_job).is_none());
        assert!(task1.is_cancelled(), "superseded main job must be cancelled immediately");

        // 释放工作线程 1 之前，工作线程 2 必须先完成 req 2。
        let ev = rx.recv_timeout(Duration::from_secs(3));
        assert!(matches!(ev, Ok(Event::Loaded { req: 2, result: Ok(_) })), "second worker must finish without waiting for slow worker");

        // 释放工作线程 1，验证其已取消的过期结果既不投递也不入缓存。
        *release.0.lock().unwrap_or_else(PoisonError::into_inner) = true;
        release.1.notify_all();
        assert!(rx.recv_timeout(Duration::from_millis(120)).is_err(), "stale/cancelled result must be discarded");
        assert!(!decoder.lock().cache.contains(&slow_key), "stale/cancelled decode must not be cached");
        assert!(decoder.request(make_job(3, fast_loc, Task::silent())).is_some(), "fresh decode should be cached");
    }
}
