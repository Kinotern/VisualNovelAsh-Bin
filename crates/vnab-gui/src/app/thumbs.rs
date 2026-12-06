//! 栏列表缩略图后台解码池与有界 LRU 缓存（供图片目录网格缩略图模式使用）。
//!
//! - 后台 LIFO 工作池（1–4 线程）：优先解码当前屏幕可见区域最新请求的缩略图，快速滚动自动丢弃过旧任务；
//! - 支持所有已注册引擎图片格式与标准图像格式；
//! - 内存有界缓存（上限 [`CACHE_CAP`] 张），自动淘汰最早条目，零阻塞 UI 线程。

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Condvar, Mutex, PoisonError};

use gpui::RenderImage;
use vnab_core::Task;
use vnab_core::browse::{EngineSettings, Item, Loc};
use vnab_core::engine::Game;

use crate::settings::Settings;

/// 缩略图纹理长边像素（兼顾 HiDPI 清晰度与内存开销）。
pub const LIST_THUMB_PX: u32 = 160;
/// 网格单张卡片理想宽度（像素，实际随栏宽弹性均分）。
pub const TILE_W: f32 = 104.0;
/// 网格单行固定高度（像素，供 `uniform_list` 虚拟滚动使用）。
pub const TILE_ROW_H: f32 = 122.0;
/// 网格卡片间距（像素）。
pub const TILE_GAP: f32 = 6.0;
/// 开启缩略图模式时，过窄图片栏自动展开到的舒适宽度（约 3 列卡片）。
pub const THUMB_DEFAULT_COL_W: f32 = 360.0;
/// 内存中保留的缩略图纹理上限。
const CACHE_CAP: usize = 512;
/// 后台队列最大待处理请求数（超出时淘汰最旧的已滚出视野请求）。
const QUEUE_CAP: usize = 128;

/// 按当前栏宽计算网格每行可容纳的卡片列数（至少 1 列）。
#[must_use]
pub fn grid_cols(col_width: f32) -> usize {
    let usable = (col_width - 12.0 - crate::scrollbar::GUTTER).max(TILE_W);
    (((usable + TILE_GAP) / (TILE_W + TILE_GAP)).floor() as usize).max(1)
}

/// 单条缩略图的解码状态。
pub enum ThumbState {
    Loading,
    Ready(Arc<RenderImage>),
    Failed(String),
}

struct ThumbJob {
    key: String,
    loc: Loc,
    game: Option<Arc<dyn Game>>,
    settings: EngineSettings,
}

struct PoolShared {
    queue: Mutex<VecDeque<ThumbJob>>,
    cv: Condvar,
    alive: AtomicBool,
    busy: AtomicUsize,
}

struct ThumbPool {
    shared: Arc<PoolShared>,
}

impl ThumbPool {
    fn new(tx: Sender<(String, Result<Arc<RenderImage>, String>)>) -> Self {
        let shared = Arc::new(PoolShared { queue: Mutex::new(VecDeque::new()), cv: Condvar::new(), alive: AtomicBool::new(true), busy: AtomicUsize::new(0) });
        let threads = std::thread::available_parallelism().map_or(2, |n| n.get()).clamp(1, 4);
        for _ in 0..threads {
            let shared = shared.clone();
            let tx = tx.clone();
            std::thread::spawn(move || worker_loop(&shared, &tx));
        }
        Self { shared }
    }

    fn push(&self, job: ThumbJob) -> Option<String> {
        let mut q = self.shared.queue.lock().unwrap_or_else(PoisonError::into_inner);
        let evicted = if q.len() >= QUEUE_CAP { q.pop_front().map(|j| j.key) } else { None };
        q.push_back(job);
        self.shared.cv.notify_one();
        evicted
    }

    fn clear_queue(&self) {
        self.shared.queue.lock().unwrap_or_else(PoisonError::into_inner).clear();
    }

    fn pending(&self) -> usize {
        self.shared.queue.lock().unwrap_or_else(PoisonError::into_inner).len() + self.shared.busy.load(Ordering::Relaxed)
    }
}

impl Drop for ThumbPool {
    fn drop(&mut self) {
        self.shared.alive.store(false, Ordering::Relaxed);
        self.shared.queue.lock().unwrap_or_else(PoisonError::into_inner).clear();
        self.shared.cv.notify_all();
    }
}

fn worker_loop(shared: &PoolShared, tx: &Sender<(String, Result<Arc<RenderImage>, String>)>) {
    loop {
        let job = {
            let mut q = shared.queue.lock().unwrap_or_else(PoisonError::into_inner);
            loop {
                if !shared.alive.load(Ordering::Relaxed) {
                    return;
                }
                // LIFO：优先解码刚进入视野的新请求。
                if let Some(j) = q.pop_back() {
                    break j;
                }
                q = shared.cv.wait(q).unwrap_or_else(PoisonError::into_inner);
            }
        };
        shared.busy.fetch_add(1, Ordering::Relaxed);
        let res = decode_thumb(&job.loc, job.game.as_ref(), &job.settings);
        shared.busy.fetch_sub(1, Ordering::Relaxed);
        if tx.send((job.key, res)).is_err() {
            return;
        }
    }
}

fn decode_thumb(loc: &Loc, game: Option<&Arc<dyn Game>>, settings: &EngineSettings) -> Result<Arc<RenderImage>, String> {
    let content = crate::model::load(loc, game, settings, &Task::silent()).map_err(|e| format!("{e:#}"))?;
    let frames = content.body.frames().ok_or_else(|| "no image frames".to_owned())?;
    let first = frames.first().ok_or_else(|| tr!("图像不含任何帧", "Image contains no frames").to_owned())?;
    let thumb = crate::viewer::logic::thumbnail(first, LIST_THUMB_PX).ok_or_else(|| "transparent".to_owned())?;
    crate::preview::render_image(&thumb).map_err(|e| format!("{e:#}"))
}

/// 浏览器持有的栏缩略图缓存与后台解码调度器。
pub struct ThumbStore {
    pool: ThumbPool,
    rx: Receiver<(String, Result<Arc<RenderImage>, String>)>,
    entries: HashMap<String, ThumbState>,
    order: VecDeque<String>,
    inflight: HashSet<String>,
}

impl ThumbStore {
    #[must_use]
    pub fn new() -> Self {
        let (tx, rx) = channel();
        Self { pool: ThumbPool::new(tx), rx, entries: HashMap::new(), order: VecDeque::new(), inflight: HashSet::new() }
    }

    /// 查缓存；未命中时立即排入后台 LIFO 解码池并返回 [`ThumbState::Loading`]。
    pub fn get_or_request(&mut self, item: &Item, game: Option<Arc<dyn Game>>, settings: &Settings) -> &ThumbState {
        let key = item.loc.cache_key();
        if !self.entries.contains_key(&key) {
            let es = game.as_ref().map_or_else(|| settings.global(), |g| settings.engine(g.engine().id()));
            self.entries.insert(key.clone(), ThumbState::Loading);
            self.order.push_back(key.clone());
            self.inflight.insert(key.clone());
            if let Some(dropped) = self.pool.push(ThumbJob { key: key.clone(), loc: item.loc.clone(), game, settings: es }) {
                self.inflight.remove(&dropped);
                if matches!(self.entries.get(&dropped), Some(ThumbState::Loading)) {
                    self.entries.remove(&dropped);
                }
            }
            while self.entries.len() > CACHE_CAP {
                let Some(old) = self.order.pop_front() else { break };
                if old != key && !self.inflight.contains(&old) {
                    self.entries.remove(&old);
                }
            }
        }
        self.entries.get(&key).unwrap_or(&ThumbState::Loading)
    }

    /// 每帧最多吸收 32 张刚解码完的缩略图，避免单帧突变；返回是否有新结果到达。
    pub fn drain(&mut self) -> bool {
        let mut any = false;
        for _ in 0..32 {
            let Ok((key, res)) = self.rx.try_recv() else { break };
            self.inflight.remove(&key);
            if let std::collections::hash_map::Entry::Occupied(mut e) = self.entries.entry(key) {
                let state = match res {
                    Ok(img) => ThumbState::Ready(img),
                    Err(err) => ThumbState::Failed(err),
                };
                e.insert(state);
                any = true;
            }
        }
        any
    }

    pub fn clear(&mut self) {
        self.pool.clear_queue();
        self.entries.clear();
        self.order.clear();
        self.inflight.clear();
    }

    #[must_use]
    pub fn has_pending(&self) -> bool {
        self.pool.pending() > 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn grid_cols_scales_cleanly_with_column_width() {
        assert_eq!(grid_cols(180.0), 1);
        assert_eq!(grid_cols(240.0), 2);
        assert_eq!(grid_cols(360.0), 3);
        assert_eq!(grid_cols(480.0), 4);
    }
}
