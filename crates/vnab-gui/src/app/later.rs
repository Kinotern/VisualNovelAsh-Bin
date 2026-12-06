//! 读取只在用户点“停止”（栏里或控制台）、关窗口时才停：收起的栏、被新的列出顶替的那一次都留在后台读完
//! （读得久的照样在控制台里显示成任务，结果靠编号区分，不覆盖新的）；打开之后游戏自己在后台接着做的事
//! （[`vnab_core::engine::Game::background`]，如恢复哈希名）也是一个控制台任务，完成前不提前展示半成品列表或触发预览。

use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui::Context;
use vnab_core::Task;
use vnab_core::engine::Game;
use vnab_core::log::Line;
use vnab_core::task::Level;

use super::{Browser, Running};
use crate::model;

/// 离开了栏、还在读的一次列出。
pub struct Detached {
    pub seq: u64,
    pub task: Task,
    pub title: String,
    pub started: Instant,
    /// 已经显示成控制台任务了。
    pub shown: bool,
}

/// 一个游戏在后台做的事：控制台任务的编号。
pub struct Background {
    pub game: Arc<dyn Game>,
    pub job: u64,
}

/// 列出读到这么久才显示成控制台任务。
pub const PROMOTE_AFTER: Duration = Duration::from_millis(400);

impl Browser {
    /// 收起 `from` 起的栏：还在读的不停，留在后台读完。
    pub(super) fn drop_columns(&mut self, from: usize) {
        let from = from.min(self.columns.len());
        let gone: Vec<super::column::Column> = self.columns.drain(from..).collect();
        for c in &gone {
            self.detach(c);
        }
        if self.columns.is_empty() {
            self.focus_preview = false;
        }
    }

    /// 一栏的这次列出不再要了（栏收起、被新的列出顶替）：还在读就留在后台读完；它等的是别处的读取的不另记。
    pub(super) fn detach(&mut self, c: &super::column::Column) {
        if c.loading && c.list_seq != 0 && !self.joined.contains(&c.list_seq) {
            self.detached.push(Detached { seq: c.list_seq, task: c.task.clone(), title: c.title.clone(), started: c.list_started, shown: c.job.is_some() });
        }
    }

    /// 离开了栏、读得久了的列出也显示成控制台任务（停止在控制台里）。
    pub(super) fn promote_detached(&mut self) {
        for k in 0..self.detached.len() {
            let Some(d) = self.detached.get(k) else { continue };
            if d.shown || d.started.elapsed() < PROMOTE_AFTER {
                continue;
            }
            let id = self.next_id;
            self.next_id += 1;
            let title = trf!("读取 {}", "Read {}", d.title);
            let running = Running {
                id,
                title: title.clone(),
                task: d.task.clone(),
                started: d.started,
                ended: None,
                listing: Some(d.seq),
                refresh_preview: false,
                written_path: None,
            };
            self.console.tasks.push(running);
            if let Some(d) = self.detached.get_mut(k) {
                d.shown = true;
            }
            self.put(Line { level: Level::Heading, cat: vnab_core::log::Cat::Task.name().to_owned(), text: title, ..Line::default() });
        }
    }

    /// 一次列出读完了：不再记着它。
    pub(super) fn forget_listing(&mut self, seq: u64) {
        self.detached.retain(|d| d.seq != seq);
        self.joined.remove(&seq);
    }

    /// 刚打开的游戏要在后台接着做的事：起一个控制台任务（同一个游戏只起一次）。返回后台任务是否在运行。
    pub(super) fn start_background(&mut self, g: &Arc<dyn Game>, cx: &mut Context<Self>) -> bool {
        if self.background.iter().any(|b| Arc::ptr_eq(&b.game, g)) {
            return true;
        }
        let Some(title) = g.background_title() else { return false };
        let job = self.next_id;
        self.background.push(Background { game: g.clone(), job });
        let game = g.clone();
        self.spawn_task(title, cx, move |task| game.background(task));
        true
    }

    /// 后台的任务结束了（列出由任务结束时的刷新重新做）。
    pub(super) fn background_ended(&mut self, job: u64) {
        self.background.retain(|b| b.job != job);
    }

    /// 某个游戏是否仍有后台读取/恢复任务在运行：有则返回该任务与开始时间。
    pub(super) fn background_of(&self, game: &Arc<dyn Game>) -> Option<(Task, Instant)> {
        let job = self.background.iter().find(|b| Arc::ptr_eq(&b.game, game))?.job;
        self.console.tasks.iter().find(|t| t.id == job && t.ended.is_none()).map(|t| (t.task.clone(), t.started))
    }

    /// 某一栏是否仍在读取（栏自身列出中，或其所属游戏仍有后台恢复任务在跑）：完成前不提前渲染列表或预览。
    pub(crate) fn column_busy(&self, col: &super::column::Column) -> Option<(Task, Instant)> {
        if let Some(g) = &col.game
            && let Some(bg) = self.background_of(g)
        {
            return Some(bg);
        }
        col.loading.then(|| (col.task.clone(), col.list_started))
    }

    /// 关窗口：全部停下（列出、离开了栏的列出、控制台任务、正在打开的游戏）。
    pub(super) fn cancel_everything(&mut self) {
        for c in &self.columns {
            c.task.cancel();
        }
        for d in &self.detached {
            d.task.cancel();
        }
        for t in &self.console.tasks {
            t.task.cancel();
        }
        model::openings().cancel_all();
    }
}
