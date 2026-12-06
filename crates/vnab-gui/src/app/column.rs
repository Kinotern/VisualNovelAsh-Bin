//! 浏览器分栏数据模型：条目列表、筛选与排序。

use super::*;

/// 分栏下虚拟文件夹的展平视图（用于分组封包内跨层筛选）。
pub struct DeepView {
    pub items: Vec<Item>,
    /// 通向各条目的虚拟文件夹路径链。
    pub chains: Vec<Vec<Item>>,
    /// 按位置键索引的各虚拟文件夹子项。
    pub children: HashMap<String, Vec<Item>>,
}

/// 单个浏览器分栏状态。
pub struct Column {
    pub id: u64,
    /// `None` 表示第 0 栏（起始位置列表）。
    pub loc: Option<Loc>,
    pub title: String,
    pub game: Option<Arc<dyn Game>>,
    pub items: Vec<Item>,
    /// 筛选词非空时启用的虚拟目录深度展平列表。
    pub deep: Option<DeepView>,
    pub deep_loading: bool,
    /// 筛选后对应 [`Column::source`] 的可见行下标。
    pub view: Vec<usize>,
    /// 当前在 `view` 中选中的行号。
    pub selected: Option<usize>,
    pub marks: nav::Marks,
    pub filter: String,
    pub sort: Sort,
    pub width: f32,
    /// 切到缩略图网格时记住之前的列表宽度，切回列表时恢复。
    pub saved_list_width: Option<f32>,
    pub scroll: UniformListScrollHandle,
    pub loading: bool,
    pub error: Option<String>,
    /// 最近一次列举被用户取消（错误文本作提示展示，不按失败标红）。
    pub cancelled: bool,
    /// 正在进行的列举任务句柄（栏头轮询其进度，点击停止即取消）。
    pub task: Task,
    /// 当前列举序号、起始时间以及耗时较长升级为控制台任务后的状态记录。
    pub list_seq: u64,
    pub list_started: Instant,
    pub job: Option<u64>,
    /// 不列出引擎报告为没被游戏引用的项（全局设置“隐藏未引用的文件”）。
    pub hide_unused: bool,
    /// 这一栏列出时认出的游戏（引擎、游戏目录），打开完成之前顶栏就用它显示“当前游戏”一组。
    pub shell: Option<(&'static dyn vnab_core::engine::Engine, PathBuf)>,
    /// 栏头排序按钮的屏幕区域（供排序菜单锚定在按钮下缘）。
    pub sort_anchor: Rc<Cell<Bounds<Pixels>>>,
}

impl Column {
    pub(super) fn new(id: u64, loc: Option<Loc>, title: String, game: Option<Arc<dyn Game>>) -> Self {
        Self {
            id,
            loc,
            title,
            game,
            items: Vec::new(),
            deep: None,
            deep_loading: false,
            view: Vec::new(),
            selected: None,
            marks: nav::Marks::default(),
            filter: String::new(),
            sort: Sort::default(),
            width: COLUMN_W,
            saved_list_width: None,
            scroll: UniformListScrollHandle::new(),
            loading: false,
            error: None,
            cancelled: false,
            task: Task::silent(),
            list_seq: 0,
            list_started: Instant::now(),
            job: None,
            hide_unused: false,
            shell: None,
            sort_anchor: Rc::new(Cell::new(Bounds::default())),
        }
    }

    /// 当前分栏是否正展示深度展平列表。
    pub fn deep_active(&self) -> bool {
        !self.filter.is_empty() && self.deep.is_some()
    }

    /// 返回 `view` 当前索引的底层条目切片。
    pub fn source(&self) -> &[Item] {
        match &self.deep {
            Some(d) if !self.filter.is_empty() => &d.items,
            _ => &self.items,
        }
    }

    pub fn item(&self, row: usize) -> Option<&Item> {
        self.view.get(row).and_then(|&i| self.source().get(i))
    }

    pub fn selected_item(&self) -> Option<&Item> {
        self.selected.and_then(|r| self.item(r))
    }

    pub(super) fn selected_key(&self) -> Option<String> {
        self.selected_item().map(|i| i.loc.key())
    }

    pub(super) fn selected_name(&self) -> Option<String> {
        self.selected_item().map(|i| i.name.clone())
    }

    pub(super) fn has_groups(&self) -> bool {
        self.items.iter().any(|i| i.kind == ItemKind::Group)
    }

    /// 本栏当前列表是否包含图片文件（供栏头显示缩略图网格切换按钮及启用网格模式）。
    pub fn has_images(&self) -> bool {
        self.source().iter().any(|i| i.kind == ItemKind::File && i.tag.media == vnab_core::browse::Media::Image)
    }

    /// 重新计算筛选视图；若原选中项仍在结果中则保持其选中状态。
    pub(super) fn refilter(&mut self) {
        let key = self.selected_key();
        let name = self.selected_name();
        self.apply_filter_named(key, name);
    }

    pub(super) fn apply_filter(&mut self, key: Option<String>) {
        self.apply_filter_named(key, None);
    }

    /// 按原 `loc.key()` 优先恢复选中项；当同一文件在刷新后切换了位置形态（如普通 PE 升级为 `EmbeddedDir`）时按文件名回退匹配。
    pub(super) fn apply_filter_named(&mut self, key: Option<String>, name: Option<String>) {
        let hide = self.hide_unused;
        let view: Vec<usize> = nav::filter_rows(self.source(), &self.filter)
            .into_iter()
            .filter(|&i| !(hide && self.source().get(i).is_some_and(|it| it.tag.refs == vnab_core::browse::Refs::Unused)))
            .collect();
        let selected = key
            .and_then(|k| view.iter().position(|&i| self.source().get(i).is_some_and(|it| it.loc.key() == k)))
            .or_else(|| name.and_then(|n| view.iter().position(|&i| self.source().get(i).is_some_and(|it| it.name == n))));
        self.view = view;
        self.selected = selected;
        self.marks.clear();
    }

    pub(super) fn row_of_key(&self, key: &str) -> Option<usize> {
        (0..self.view.len()).find(|&r| self.item(r).is_some_and(|i| i.loc.key() == key))
    }

    pub(super) fn row_of_name(&self, name: &str) -> Option<usize> {
        (0..self.view.len()).find(|&r| self.item(r).is_some_and(|i| i.name == name || i.loc.file_name() == name))
    }

    /// 重新排序条目（含深度展平列表）并保持原选中项。
    pub(super) fn resort(&mut self) {
        let key = self.selected_key();
        let name = self.selected_name();
        nav::sort_items(&mut self.items, self.sort);
        if let Some(d) = &mut self.deep {
            sort_deep(d, self.sort);
        }
        self.apply_filter_named(key, name);
    }
}

pub(super) fn sort_deep(d: &mut DeepView, sort: Sort) {
    let mut pairs: Vec<(Item, Vec<Item>)> = std::mem::take(&mut d.items).into_iter().zip(std::mem::take(&mut d.chains)).collect();
    pairs.sort_by(|a, b| nav::compare_items(&a.0, &b.0, sort));
    (d.items, d.chains) = pairs.into_iter().unzip();
    for c in d.children.values_mut() {
        nav::sort_items(c, sort);
    }
}
