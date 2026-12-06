//! 统一菜单数据模型：五段式分区、锚点、菜单项、去重构造器与键盘导航状态。

use std::collections::HashSet;

use gpui::{Bounds, Pixels, Point, ScrollHandle, point, px};

/// 固定五段分区：组间自动插入单条分隔线，空组自动跳过，杜绝首尾或连续分隔线。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum MenuGroup {
    /// 组 1：看 / 视图交互 / 编辑操作 / 排序。
    Primary = 0,
    /// 组 2：导出 / 静态脱壳。
    Export = 1,
    /// 组 3：复制 / 定位。
    Clipboard = 2,
    /// 组 4：写回工作目录（默认自动插灰色标题，所有项强制 `danger = true`）。
    Write = 3,
    /// 组 5：列表管理 / 移除。
    Manage = 4,
}

/// 弹层锚点定位方式。
#[derive(Debug, Clone, Copy)]
pub enum MenuAnchor {
    /// 右键菜单：跟随鼠标坐标并自动贴边防出窗。
    Cursor(Point<Pixels>),
    /// 下拉按钮菜单（工具 ▾、导出…、更多 ▾、排序、音轨、配乐）：紧贴按钮下缘左对齐展开。
    Below(Bounds<Pixels>),
}

impl MenuAnchor {
    /// 计算给 `gpui::anchored().position(...)` 的左上角屏幕坐标。
    #[must_use]
    pub fn origin(self) -> Point<Pixels> {
        match self {
            Self::Cursor(p) => p,
            Self::Below(b) => {
                if f32::from(b.size.width) > 0. {
                    point(b.left(), b.bottom() + px(4.))
                } else {
                    b.origin
                }
            }
        }
    }

    /// 优先用按钮边界下缘定位；按钮尚未完成首次布局（宽为 0）时回退至鼠标坐标。
    #[must_use]
    pub fn below_or_cursor(bounds: Bounds<Pixels>, fallback: Point<Pixels>) -> Self {
        if f32::from(bounds.size.width) > 0. { Self::Below(bounds) } else { Self::Cursor(fallback) }
    }
}

/// 文本单行输入框的标准编辑操作。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextInputOp {
    Cut,
    Copy,
    Paste,
    SelectAll,
}

/// 菜单中的一条具体可执行（或禁用展示）项。
#[derive(Clone)]
pub struct MenuItem<A> {
    /// 稳定去重与守卫测试标识（如 `"export.raw"`、`"clip.copy_name"`）。
    pub id: String,
    pub label: String,
    /// 右侧灰色辅助信息（格式说明或目标目录）。
    pub note: String,
    /// 独立快捷键列（如 `"Ctrl+C"`、`"F5"`），绝不拼进 `label`。
    pub shortcut: Option<&'static str>,
    /// 左侧固定勾选槽：`Some(true)` 显示 `✓`，`Some(false)` 保留对齐空位，`None` 不占槽（除非同菜单有其他勾选项）。
    pub checked: Option<bool>,
    /// 禁用态恒使用 `tertiary()` 渲染，严格优先于 `danger`。
    pub enabled: bool,
    /// 危险操作（写回 / 删除 / 移除），启用时标红。
    pub danger: bool,
    pub tooltip: Option<String>,
    pub action: A,
}

impl<A> MenuItem<A> {
    pub fn new(id: impl Into<String>, label: impl Into<String>, action: A) -> Self {
        Self { id: id.into(), label: label.into(), note: String::new(), shortcut: None, checked: None, enabled: true, danger: false, tooltip: None, action }
    }

    #[must_use]
    pub fn note(mut self, note: impl Into<String>) -> Self {
        self.note = note.into();
        self
    }

    #[must_use]
    pub fn shortcut(mut self, shortcut: &'static str) -> Self {
        self.shortcut = Some(shortcut);
        self
    }

    #[must_use]
    pub fn checked(mut self, on: bool) -> Self {
        self.checked = Some(on);
        self
    }

    #[must_use]
    pub fn enabled(mut self, on: bool) -> Self {
        self.enabled = on;
        self
    }

    #[must_use]
    pub fn danger(mut self, on: bool) -> Self {
        self.danger = on;
        self
    }
}

/// 菜单内的一行元素（可执行项已装箱以消除枚举体膨胀）。
#[derive(Clone)]
pub enum MenuEntry<A> {
    Item(Box<MenuItem<A>>),
    Heading(String),
    Separator,
    Loading,
}

impl<A> MenuEntry<A> {
    #[cfg(test)]
    #[must_use]
    pub fn as_item(&self) -> Option<&MenuItem<A>> {
        match self {
            Self::Item(it) => Some(it),
            _ => None,
        }
    }

    #[must_use]
    pub fn is_enabled_item(&self) -> bool {
        matches!(self, Self::Item(it) if it.enabled)
    }
}

/// 最终可渲染的菜单模型（保证五段递增、无首尾或连续分隔线、同菜单 ID 与可见文案唯一）。
#[derive(Clone)]
pub struct MenuModel<A> {
    pub entries: Vec<MenuEntry<A>>,
}

impl<A> Default for MenuModel<A> {
    fn default() -> Self {
        Self { entries: Vec::new() }
    }
}

impl<A> MenuModel<A> {
    /// 菜单没有任何具体项也没有“读取中”占位时为空，宿主绝不弹出空壳框。
    #[must_use]
    pub fn is_empty(&self) -> bool {
        !self.entries.iter().any(|e| matches!(e, MenuEntry::Item(_) | MenuEntry::Loading))
    }

    /// 菜单中是否存在至少一条可勾选槽（若有，则所有项左侧统一预留 14 px 对齐槽）。
    #[must_use]
    pub fn has_check_column(&self) -> bool {
        self.entries.iter().any(|e| matches!(e, MenuEntry::Item(it) if it.checked.is_some()))
    }

    /// 第一条可点击项的行号。
    #[must_use]
    pub fn first_enabled(&self) -> Option<usize> {
        self.entries.iter().position(MenuEntry::is_enabled_item)
    }

    /// 最后一条可点击项的行号。
    #[must_use]
    pub fn last_enabled(&self) -> Option<usize> {
        self.entries.iter().rposition(MenuEntry::is_enabled_item)
    }

    /// 从当前高亮位置按 `delta`（`+1` 向下、`-1` 向上）循环移动到下一个可点击项；跳过分隔线、标题、加载行与禁用项。
    #[must_use]
    pub fn step_enabled(&self, cur: Option<usize>, delta: isize) -> Option<usize> {
        let enabled: Vec<usize> = self.entries.iter().enumerate().filter_map(|(i, e)| e.is_enabled_item().then_some(i)).collect();
        if enabled.is_empty() {
            return None;
        }
        let n = enabled.len();
        match cur.and_then(|c| enabled.iter().position(|&i| i == c)) {
            Some(pos) => {
                let next = (pos as isize + delta).rem_euclid(n as isize) as usize;
                Some(enabled[next])
            }
            None => Some(if delta < 0 { enabled[n - 1] } else { enabled[0] }),
        }
    }

    /// 读取指定行号的可执行动作（仅当该行存在且 `enabled == true` 时返回）。
    #[must_use]
    pub fn action_at(&self, idx: usize) -> Option<&A> {
        match self.entries.get(idx) {
            Some(MenuEntry::Item(it)) if it.enabled => Some(&it.action),
            _ => None,
        }
    }
}

/// 归一化菜单项可见文案用于跨通道精确查重：仅折叠首尾空白与大小写，**不剥离尾 `…`**
/// （使单条目另存为 `导出为 PNG…` 与工作流工具互不误吞）。
#[must_use]
pub fn norm_label(s: &str) -> String {
    s.trim().to_lowercase()
}

/// 五段式有序菜单构建器：按 [`MenuGroup`] 归类、稳定 ID 与文案去重、自动插入组间分隔线与写回组标题。
pub struct MenuBuilder<A> {
    groups: [Vec<MenuEntry<A>>; 5],
    seen_ids: HashSet<String>,
    seen_labels: [HashSet<String>; 5],
    write_heading: bool,
}

impl<A> Default for MenuBuilder<A> {
    fn default() -> Self {
        Self::new()
    }
}

impl<A> MenuBuilder<A> {
    #[must_use]
    pub fn new() -> Self {
        Self {
            groups: [Vec::new(), Vec::new(), Vec::new(), Vec::new(), Vec::new()],
            seen_ids: HashSet::new(),
            seen_labels: [HashSet::new(), HashSet::new(), HashSet::new(), HashSet::new(), HashSet::new()],
            write_heading: true,
        }
    }

    /// 禁用 `MenuGroup::Write` 顶部的默认“写回（改动写进工作目录）”标题（如顶栏多组工具自带自定义标题时使用）。
    #[must_use]
    pub fn without_write_heading(mut self) -> Self {
        self.write_heading = false;
        self
    }

    /// 向指定分组追加一条可执行项；若同菜单内 `id` 已存在或同组内可见标签重复，则跳过并返回 `false`。
    /// 写入 `MenuGroup::Write` 的项自动标记 `danger = true`。
    pub fn push(&mut self, group: MenuGroup, mut item: MenuItem<A>) -> bool {
        if group == MenuGroup::Write {
            item.danger = true;
        }
        let g = group as usize;
        let lbl = norm_label(&item.label);
        if item.id.is_empty() || lbl.is_empty() || !self.seen_ids.insert(item.id.clone()) || !self.seen_labels[g].insert(lbl) {
            return false;
        }
        self.groups[g].push(MenuEntry::Item(Box::new(item)));
        true
    }

    /// 向指定分组追加灰色小标题（仅当后续有同组内容时保留）。
    pub fn push_heading(&mut self, group: MenuGroup, title: impl Into<String>) {
        self.groups[group as usize].push(MenuEntry::Heading(title.into()));
    }

    /// 向指定分组追加组内分隔线（构建时会清洗多余的首尾/连续分隔线）。
    pub fn push_separator(&mut self, group: MenuGroup) {
        self.groups[group as usize].push(MenuEntry::Separator);
    }

    /// 向指定分组追加“读取中…”占位行（同组最多保留一条）。
    pub fn push_loading(&mut self, group: MenuGroup) {
        let bucket = &mut self.groups[group as usize];
        if !bucket.iter().any(|e| matches!(e, MenuEntry::Loading)) {
            bucket.push(MenuEntry::Loading);
        }
    }

    /// 按严格五段顺序拼装最终 [`MenuModel`]，自动插入写回组标题并清除孤立标题及首尾/连续分隔线。
    #[must_use]
    pub fn build(self) -> MenuModel<A> {
        let mut out: Vec<MenuEntry<A>> = Vec::new();
        for (gi, raw_group) in self.groups.into_iter().enumerate() {
            let cleaned = clean_group(raw_group);
            if !cleaned.iter().any(|e| matches!(e, MenuEntry::Item(_) | MenuEntry::Loading)) {
                continue;
            }
            if !out.is_empty() {
                out.push(MenuEntry::Separator);
            }
            if gi == MenuGroup::Write as usize && self.write_heading && !matches!(cleaned.first(), Some(MenuEntry::Heading(_))) {
                out.push(MenuEntry::Heading(tr!("写回（改动写进工作目录）", "Write back (into the work folder)").to_owned()));
            }
            out.extend(cleaned);
        }
        MenuModel { entries: clean_separators(out) }
    }
}

/// 清洗单组内的首尾/连续分隔线，以及后面没有紧跟任何真实项的空标题。
fn clean_group<A>(entries: Vec<MenuEntry<A>>) -> Vec<MenuEntry<A>> {
    let entries = clean_separators(entries);
    let mut out = Vec::with_capacity(entries.len());
    for (i, e) in entries.iter().enumerate() {
        if matches!(e, MenuEntry::Heading(_)) {
            let has_following_item = entries[i + 1..]
                .iter()
                .take_while(|x| !matches!(x, MenuEntry::Separator | MenuEntry::Heading(_)))
                .any(|x| matches!(x, MenuEntry::Item(_) | MenuEntry::Loading));
            if !has_following_item {
                continue;
            }
        }
        out.push(i);
    }
    let mut keep = vec![false; entries.len()];
    for i in out {
        keep[i] = true;
    }
    let filtered: Vec<MenuEntry<A>> = entries.into_iter().enumerate().filter_map(|(i, e)| keep[i].then_some(e)).collect();
    clean_separators(filtered)
}

fn clean_separators<A>(entries: Vec<MenuEntry<A>>) -> Vec<MenuEntry<A>> {
    let mut out: Vec<MenuEntry<A>> = Vec::with_capacity(entries.len());
    for e in entries {
        if matches!(e, MenuEntry::Separator) && (out.is_empty() || matches!(out.last(), Some(MenuEntry::Separator))) {
            continue;
        }
        out.push(e);
    }
    while matches!(out.last(), Some(MenuEntry::Separator)) {
        out.pop();
    }
    out
}

/// 窗口当前打开的单个菜单实例状态（含滚动句柄与键盘/悬停联动高亮行号）。
pub struct MenuState<A> {
    pub id: &'static str,
    pub anchor: MenuAnchor,
    pub model: MenuModel<A>,
    pub highlighted: Option<usize>,
    pub scroll: ScrollHandle,
}

impl<A> MenuState<A> {
    /// 构建可打开的菜单状态；若 `model` 为空返回 `None`（统一空壳守卫）。
    #[must_use]
    pub fn new(id: &'static str, anchor: MenuAnchor, model: MenuModel<A>) -> Option<Self> {
        if model.is_empty() {
            return None;
        }
        Some(Self { id, anchor, model, highlighted: None, scroll: ScrollHandle::new() })
    }

    /// 异步补齐引擎工具/动作后原地替换菜单内容；保留仍在有效范围内的键盘高亮。
    pub fn replace_model(&mut self, model: MenuModel<A>) {
        let prev = self.highlighted;
        self.model = model;
        self.highlighted = prev.filter(|&i| self.model.entries.get(i).is_some_and(MenuEntry::is_enabled_item));
    }

    /// 按方向增量移动键盘高亮并滚动至可见。
    pub fn move_highlight(&mut self, delta: isize) -> bool {
        let next = self.model.step_enabled(self.highlighted, delta);
        if next != self.highlighted {
            self.highlighted = next;
            self.scroll_to_highlighted();
            true
        } else {
            false
        }
    }

    /// 跳转到第一条（`last = false`）或最后一条（`last = true`）可点击项。
    pub fn highlight_edge(&mut self, last: bool) -> bool {
        let next = if last { self.model.last_enabled() } else { self.model.first_enabled() };
        if next != self.highlighted {
            self.highlighted = next;
            self.scroll_to_highlighted();
            true
        } else {
            false
        }
    }

    /// 取出当前键盘高亮项对应的动作。
    #[must_use]
    pub fn active_action(&self) -> Option<A>
    where
        A: Clone,
    {
        self.highlighted.and_then(|i| self.model.action_at(i).cloned())
    }

    fn scroll_to_highlighted(&self) {
        if let Some(idx) = self.highlighted {
            self.scroll.scroll_to_item(idx);
        }
    }
}
