//! 控制台日志数据模型：按 `vnab_core::log::rows` 展平记录，支持分组折叠、级别筛选、
//! 搜索与文本复制。渲染逻辑位于 [`crate::console`]，本模块不依赖 GPUI 以便单元测试。

use std::collections::{HashSet, VecDeque};

use vnab_core::log::{Line, Record, Row, RowKind, cells_text, more_text, note_text, rows};
use vnab_core::task::Level;

/// 最多保留的日志行数，超出时淘汰最早记录。
pub const LOG_MAX: usize = 5000;

/// 带圆点标识的四个筛选级别。
pub const LEVELS: [Level; 4] = [Level::Info, Level::Ok, Level::Warn, Level::Error];

fn slot(l: Level) -> Option<usize> {
    LEVELS.iter().position(|x| *x == l)
}

/// 单条日志显示行。
#[derive(Debug, Clone)]
pub struct Entry {
    pub row: Row,
    pub time: String,
    /// 行 ID（在 `ConsoleLog::rows` 中单调连续）。
    pub id: u64,
    /// 所属分组标题行的 ID。
    pub parent: Option<u64>,
    /// 所属顶层记录的日志级别（级别筛选按整条记录生效）。
    pub top: Level,
}

impl Entry {
    /// 按缩进深度格式化为纯文本（供搜索与复制使用）。
    #[must_use]
    pub fn text(&self) -> String {
        let pad = "  ".repeat(usize::from(self.row.depth));
        let body = match &self.row.kind {
            RowKind::Line { line, .. } => line.plain_text(),
            RowKind::Title(t) => t.clone(),
            RowKind::Columns(c) | RowKind::Cells(c) => cells_text(c, &self.row.widths),
            RowKind::Pair(p) => {
                let w = self.row.widths.first().copied().unwrap_or(0);
                let mut s = format!("{}  {}", vnab_core::log::align(&p.key, w, false), p.value);
                if !p.note.is_empty() {
                    s = format!("{s}  {}", note_text(&p.note));
                }
                s
            }
            RowKind::More { n, report } => more_text(*n, report),
        };
        format!("{pad}{body}")
    }

    /// 若本行为普通日志行则返回其 [`Line`]。
    #[must_use]
    pub fn line(&self) -> Option<&Line> {
        match &self.row.kind {
            RowKind::Line { line, .. } => Some(line),
            _ => None,
        }
    }
}

/// 日志缓冲及其筛选/折叠视图状态。
#[derive(Debug, Default)]
pub struct ConsoleLog {
    rows: VecDeque<Entry>,
    next: u64,
    /// 当前已展开分组的标题行 ID 集合。
    open: HashSet<u64>,
    /// Groups showing all their items (“另外 N 个” clicked).
    all: HashSet<u64>,
    /// 被级别筛选标签隐藏的级别标记。
    pub hidden: [bool; 4],
    query: String,
    /// 各级别记录计数（供筛选标签展示）。
    counts: [usize; 4],
    /// 当前可见行对应的 `rows` 下标列表。
    visible: Vec<usize>,
    /// `visible` 中最宽行的下标（供 `UniformList::with_width_from_item` 测宽）。
    widest_shown: Option<usize>,
}

impl ConsoleLog {
    /// 在 `time` 时刻追加一条日志记录但暂不重建 `visible`（用于批量写入）。
    pub fn push_deferred(&mut self, r: &Record, time: &str) {
        let list = rows(r);
        let top = list.first().and_then(|x| match &x.kind {
            RowKind::Line { line, .. } => Some(line.level),
            _ => None,
        });
        let top = top.unwrap_or(Level::Plain);
        if let Some(i) = slot(top) {
            self.counts[i] += 1;
        }
        let base = self.next;
        for row in list {
            let id = self.next;
            self.next += 1;
            if row.open {
                self.open.insert(id);
            }
            let parent = row.group.map(|g| base + g as u64);
            self.rows.push_back(Entry { row, time: time.to_owned(), id, parent, top });
        }
        while self.rows.len() > LOG_MAX {
            if let Some(e) = self.rows.pop_front() {
                if e.row.depth == 0
                    && let Some(i) = slot(e.top)
                {
                    self.counts[i] = self.counts[i].saturating_sub(1);
                }
                self.open.remove(&e.id);
                self.all.remove(&e.id);
            }
        }
    }

    /// 在 `time` 时刻追加一条日志记录并立即刷新可见行。
    #[cfg(test)]
    pub fn push(&mut self, r: &Record, time: &str) {
        self.push_deferred(r, time);
        self.refresh();
    }

    pub fn clear(&mut self) {
        *self = Self { hidden: self.hidden, query: std::mem::take(&mut self.query), next: self.next, ..Self::default() };
    }

    /// 查询行 ID 在 `rows` 中的下标（已被淘汰时返回 `None`）。
    fn index(&self, id: u64) -> Option<usize> {
        let first = self.rows.front()?.id;
        id.checked_sub(first).map(|d| d as usize).filter(|&i| i < self.rows.len())
    }

    fn entry(&self, id: u64) -> Option<&Entry> {
        self.index(id).and_then(|i| self.rows.get(i))
    }

    /// 按当前分组展开状态判断该行是否可见。
    fn unfolded(&self, e: &Entry) -> bool {
        let Some(p) = e.parent else { return true };
        let more = matches!(e.row.kind, RowKind::More { .. });
        let own = self.open.contains(&p) && if more { !self.all.contains(&p) } else { !e.row.extra || self.all.contains(&p) };
        // 若分组标题行已被淘汰，则直接显示其残留子行。
        own && self.entry(p).is_none_or(|h| self.unfolded(h)) || self.entry(p).is_none()
    }

    fn passes_filter(&self, e: &Entry) -> bool {
        slot(e.top).is_none_or(|i| !self.hidden[i])
    }

    /// 重新计算可见行列表与最宽行索引。
    pub fn refresh(&mut self) {
        let q = self.query.to_lowercase();
        self.visible = if q.is_empty() {
            (0..self.rows.len()).filter(|&i| self.rows.get(i).is_some_and(|e| self.passes_filter(e) && self.unfolded(e))).collect()
        } else {
            // 保留命中搜索的行及其所有祖先分组标题，忽略折叠状态。
            let mut keep = vec![false; self.rows.len()];
            for (i, e) in self.rows.iter().enumerate() {
                if !self.passes_filter(e) || matches!(e.row.kind, RowKind::More { .. }) || !e.text().to_lowercase().contains(&q) {
                    continue;
                }
                keep[i] = true;
                let mut p = e.parent;
                while let Some(id) = p {
                    let Some(j) = self.index(id) else { break };
                    keep[j] = true;
                    p = self.rows.get(j).and_then(|h| h.parent);
                }
            }
            keep.iter().enumerate().filter(|x| *x.1).map(|x| x.0).collect()
        };
        self.widest_shown = self
            .visible
            .iter()
            .enumerate()
            .filter_map(|(pos, &idx)| {
                let e = self.rows.get(idx)?;
                let w = crate::preview::tabs::visual_width(&e.text()) + usize::from(e.row.depth) * 2;
                Some((pos, w))
            })
            .max_by_key(|x| x.1)
            .map(|x| x.0);
    }

    /// 返回最宽行在可见列表中的下标（供水平滚动测宽）。
    #[must_use]
    pub fn widest_row(&self) -> Option<usize> {
        self.widest_shown
    }

    pub fn set_query(&mut self, q: &str) {
        q.clone_into(&mut self.query);
        self.refresh();
    }

    /// 切换单个日志级别的显示/隐藏状态。
    pub fn toggle_level(&mut self, l: Level) {
        if let Some(i) = slot(l) {
            self.hidden[i] = !self.hidden[i];
            self.refresh();
        }
    }

    /// 返回指定级别的记录总数。
    #[must_use]
    pub fn count(&self, l: Level) -> usize {
        slot(l).map_or(0, |i| self.counts[i])
    }

    /// 按分组标题行 ID 切换展开/折叠。
    pub fn toggle_group(&mut self, id: u64) {
        if !self.open.remove(&id) {
            self.open.insert(id);
        }
        self.refresh();
    }

    #[must_use]
    pub fn is_open(&self, id: u64) -> bool {
        self.open.contains(&id)
    }

    /// Show all items of the group (“另外 N 个”).
    pub fn show_all(&mut self, group: u64) {
        self.all.insert(group);
        self.refresh();
    }

    /// 当前可见行数。
    #[must_use]
    pub fn len(&self) -> usize {
        self.visible.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }

    /// 获取第 `i` 条可见行。
    #[must_use]
    pub fn shown(&self, i: usize) -> Option<&Entry> {
        self.visible.get(i).and_then(|&k| self.rows.get(k))
    }

    /// 导出可见行 `a..=b` 的纯文本；`range` 为 `None` 时导出全部日志行（含已折叠项）。
    #[must_use]
    pub fn text(&self, range: Option<(usize, usize)>) -> String {
        let line = |e: &Entry| {
            let body = e.text();
            if e.row.depth == 0 { format!("{} {body}", e.time) } else { format!("         {body}") }
        };
        let list: Vec<String> = match range {
            Some((a, b)) => (a..=b).filter_map(|i| self.shown(i)).map(line).collect(),
            None => self.rows.iter().filter(|e| !matches!(e.row.kind, RowKind::More { .. })).map(line).collect(),
        };
        list.join("\r\n")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use vnab_core::log::{Cat, Group, Line, Table};

    fn group(n: usize) -> Record {
        let mut t = Table::new(&["项", "原因"]);
        for i in 0..n {
            t.row([format!("a{i}"), "损坏".into()]);
        }
        Group::new(Line::error(Cat::Failed, format!("{n} 项失败"))).shown(3).with(t).into()
    }

    #[test]
    fn fold_filter_search_copy() {
        let mut log = ConsoleLog::default();
        log.push(&Line::info(Cat::Read, "读取 2 个封包").into(), "10:00:00");
        log.push(&group(5), "10:00:01");
        // 折叠态仅显示顶层普通行与分组标题行。
        assert_eq!(log.len(), 2);
        let head = log.shown(1).map(|e| e.id).unwrap_or_default();
        log.toggle_group(head);
        // Head, columns, 3 rows, “另外 2 个”.
        assert_eq!(log.len(), 7);
        assert!(matches!(log.shown(6).map(|e| &e.row.kind), Some(RowKind::More { n: 2, .. })));
        log.show_all(head);
        assert_eq!(log.len(), 8);
        assert_eq!((log.count(Level::Info), log.count(Level::Error)), (1, 1));
        log.toggle_level(Level::Error);
        assert_eq!(log.len(), 1);
        log.toggle_level(Level::Error);
        log.toggle_group(head);
        log.set_query("a4");
        // 搜索命中折叠分组内的子行时，连同分组标题一并显示。
        assert_eq!(log.len(), 2);
        log.set_query("");
        let all = log.text(None);
        assert!(all.contains("a4") && all.starts_with("10:00:00 "), "{all}");
        assert_eq!(log.text(Some((0, 0))).lines().count(), 1);
    }

    #[test]
    fn trimming_keeps_the_rest_shown() {
        let mut log = ConsoleLog::default();
        for _ in 0..LOG_MAX {
            log.push_deferred(&group(20), "t");
        }
        log.refresh();
        assert!(log.rows.len() <= LOG_MAX);
        assert_ne!(log.len(), 0);
        // 淘汰顶层记录时同步递减级别计数，避免计数膨胀超出保留上限。
        assert!(log.count(Level::Error) <= LOG_MAX);
        assert!(log.widest_row().is_some());
    }

    #[test]
    fn widest_row_tracks_longest_visible_line() {
        let mut log = ConsoleLog::default();
        log.push(&Line::info(Cat::Read, "short").into(), "10:00:00");
        log.push(&Line::info(Cat::Read, "this is a much longer console log entry for horizontal scroll width").into(), "10:00:01");
        log.push(&Line::info(Cat::Read, "mid").into(), "10:00:02");
        assert_eq!(log.widest_row(), Some(1));
    }
}
