//! 与 GPUI 解耦的纯浏览逻辑（便于单元测试）：自然排序与列排序、筛选、多选、窄窗分栏布局及面包屑折叠。

use std::cmp::Ordering;
use std::collections::BTreeSet;

use vnab_core::browse::{Item, ItemKind};

use crate::settings::{Sort, SortKey};

/// 默认分栏宽度。
pub const COLUMN_W: f32 = 260.;
/// 从左侧开始隐藏分栏前，单栏可压缩到的最小宽度。
pub const COLUMN_MIN: f32 = 170.;
/// 拖拽调整分栏宽度时的下限与上限。
pub const COLUMN_DRAG_MIN: f32 = 140.;
pub const COLUMN_DRAG_MAX: f32 = 900.;

/// 自然排序：数字串按数值比较（`bg2` < `bg10`、`01` < `02` < `12`），字母忽略大小写；零堆分配原地比较。
#[must_use]
pub fn natural_cmp(a: &str, b: &str) -> Ordering {
    let (mut ra, mut rb) = (a, b);
    loop {
        match (ra.chars().next(), rb.chars().next()) {
            (None, None) => return a.cmp(b),
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some(c), Some(d)) if c.is_ascii_digit() && d.is_ascii_digit() => {
                let na = ra.bytes().take_while(u8::is_ascii_digit).count();
                let nb = rb.bytes().take_while(u8::is_ascii_digit).count();
                let sa = ra[..na].trim_start_matches('0');
                let sb = rb[..nb].trim_start_matches('0');
                let o = sa.len().cmp(&sb.len()).then_with(|| sa.cmp(sb));
                if o != Ordering::Equal {
                    return o;
                }
                ra = &ra[na..];
                rb = &rb[nb..];
            }
            (Some(c), Some(d)) => {
                let o = if c.is_ascii() && d.is_ascii() { c.to_ascii_lowercase().cmp(&d.to_ascii_lowercase()) } else { c.to_lowercase().cmp(d.to_lowercase()) };
                if o != Ordering::Equal {
                    return o;
                }
                ra = &ra[c.len_utf8()..];
                rb = &rb[d.len_utf8()..];
            }
        }
    }
}

/// 排序分组权重：目录（含虚拟目录）优先，其次封包，最后普通文件。
#[must_use]
pub fn kind_rank(k: ItemKind) -> u8 {
    match k {
        ItemKind::Dir | ItemKind::Group => 0,
        ItemKind::Archive => 1,
        ItemKind::File => 2,
    }
}

fn ext(name: &str) -> String {
    let base = name.rsplit(['\\', '/']).next().unwrap_or(name);
    base.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase()).unwrap_or_default()
}

/// 原地排序条目列表；无论升序降序均保持“目录 → 封包 → 文件”的大类顺序。
pub fn sort_items(items: &mut [Item], sort: Sort) {
    items.sort_by(|a, b| compare_items(a, b, sort));
}

/// 按 `sort` 规则比较两个条目的顺序。
#[must_use]
pub fn compare_items(a: &Item, b: &Item, sort: Sort) -> Ordering {
    let key = match sort.key {
        SortKey::Name => natural_cmp(&a.name, &b.name),
        SortKey::Date => a.time.cmp(&b.time).then_with(|| natural_cmp(&a.name, &b.name)),
        SortKey::Size => size_of(a).cmp(&size_of(b)).then_with(|| natural_cmp(&a.name, &b.name)),
        SortKey::Kind => ext(&a.name).cmp(&ext(&b.name)).then_with(|| natural_cmp(&a.name, &b.name)),
    };
    kind_rank(a.kind).cmp(&kind_rank(b.kind)).then(if sort.desc { key.reverse() } else { key })
}

fn size_of(i: &Item) -> u64 {
    match (i.kind, i.count) {
        (ItemKind::File, _) | (_, None) => i.size,
        (_, Some(n)) => n as u64,
    }
}

/// 返回 `items` 中匹配 `filter` 的行下标列表。
#[must_use]
pub fn filter_rows(items: &[Item], filter: &str) -> Vec<usize> {
    if filter.trim().is_empty() {
        return (0..items.len()).collect();
    }
    let words: Vec<String> = filter.split_whitespace().map(str::to_lowercase).collect();
    items
        .iter()
        .enumerate()
        .filter_map(|(i, it)| {
            let low = it.name.to_lowercase();
            words.iter().all(|w| low.contains(w.as_str())).then_some(i)
        })
        .collect()
}

/// 按标准格式扩展名判断文件大类（仅用于无引擎元数据的游戏外文件，不含引擎私有扩展名）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileKind {
    Image,
    Audio,
    Video,
    Text,
    Other,
}

#[must_use]
pub fn file_kind(name: &str) -> FileKind {
    let e = ext(name);
    if crate::model::is_generic_image_ext(&e) {
        FileKind::Image
    } else if crate::model::is_generic_audio_ext(&e) {
        FileKind::Audio
    } else if crate::model::is_generic_video_ext(&e) {
        FileKind::Video
    } else if is_lightweight_text_ext(&e) {
        FileKind::Text
    } else {
        FileKind::Other
    }
}

/// 返回列表行对应的类型图标（游戏内条目优先使用引擎给出的 `Item::tag.media`）。
#[must_use]
pub fn icon(item: &Item) -> &'static str {
    kind_icon(item.kind, item.tag.media, &item.name)
}

/// Same icon vocabulary for file lists that do not use the game browser's item model.
pub(crate) fn kind_icon(kind: ItemKind, media: vnab_core::browse::Media, name: &str) -> &'static str {
    use vnab_core::browse::Media;
    match kind {
        ItemKind::Dir => "📁",
        ItemKind::Group => "🗂",
        ItemKind::Archive => "📦",
        ItemKind::File => match media {
            Media::Image => "🖼",
            Media::Audio => "🎵",
            Media::Video => "🎬",
            Media::Text | Media::Script | Media::Data => "📝",
            Media::Binary => "📄",
            Media::Unknown => match file_kind(name) {
                FileKind::Image => "🖼",
                FileKind::Audio => "🎵",
                FileKind::Video => "🎬",
                FileKind::Text => "📝",
                FileKind::Other => "📄",
            },
        },
    }
}

/// 后台预取允许的最大单文件大小（2 MiB）。
const PREFETCH_MAX_BYTES: u64 = 2 << 20;

/// 适合安全预取的标准纯文本/配置扩展名（不会触发引擎重型脚本索引）。
fn is_lightweight_text_ext(e: &str) -> bool {
    matches!(e, "txt" | "json" | "ini" | "toml" | "cfg" | "csv" | "xml" | "md" | "log" | "lst")
}

/// 判断条目是否适合后台预取：仅允许不超过 2 MiB 的轻量独立图像与纯文本/配置文件
/// （游戏内条目按引擎给出的 `tag.media` 判断；游戏外按标准格式判断）。
#[must_use]
pub fn prefetchable(item: &Item) -> bool {
    use vnab_core::browse::Media;
    if item.kind != ItemKind::File || item.size > PREFETCH_MAX_BYTES || item.loc.engine_is_container() || item.tag.origin.as_ref().is_some_and(|o| o.missing) {
        return false;
    }
    match item.tag.media {
        Media::Image => true,
        Media::Text => true,
        Media::Audio | Media::Video | Media::Script | Media::Data | Media::Binary => false,
        Media::Unknown => {
            let e = ext(&item.name);
            crate::model::is_generic_image_ext(&e) || is_lightweight_text_ext(&e)
        }
    }
}

/// 单栏多选状态（基于当前过滤后视图行号）。
#[derive(Debug, Clone, Default)]
pub struct Marks {
    pub rows: BTreeSet<usize>,
    /// Shift 连续选择的锚点（上次普通点击或 Ctrl 点击的行）。
    pub anchor: Option<usize>,
}

impl Marks {
    /// 处理对 `row` 的点击；`current` 为点击前已选中的行。
    pub fn click(&mut self, row: usize, ctrl: bool, shift: bool, current: Option<usize>) {
        match (ctrl, shift) {
            (false, false) => {
                self.rows.clear();
                self.anchor = Some(row);
            }
            (true, false) => {
                if self.rows.is_empty()
                    && let Some(c) = current
                {
                    self.rows.insert(c);
                }
                if !self.rows.remove(&row) {
                    self.rows.insert(row);
                }
                self.anchor = Some(row);
            }
            (_, true) => {
                let a = self.anchor.or(current).unwrap_or(row);
                if !ctrl {
                    self.rows.clear();
                }
                self.rows.extend(a.min(row)..=a.max(row));
            }
        }
    }

    pub fn clear(&mut self) {
        self.rows.clear();
        self.anchor = None;
    }

    /// 返回操作作用的目标行集合：存在多选时取标记项，否则取当前选中项。
    #[must_use]
    pub fn targets(&self, selected: Option<usize>) -> Vec<usize> {
        if self.rows.is_empty() { selected.into_iter().collect() } else { self.rows.iter().copied().collect() }
    }

    #[must_use]
    pub fn contains(&self, row: usize) -> bool {
        self.rows.contains(&row)
    }
}

/// 将 `widths` 适配到 `avail` 像素宽度：先等比缩放至不低于 `min`，仍不足则从左侧依次隐藏分栏。
/// 返回 `(首个可见分栏索引, 各可见分栏宽度)`。
#[must_use]
pub fn fit_columns(widths: &[f32], avail: f32, min: f32) -> (usize, Vec<f32>) {
    let mut first = 0;
    loop {
        let rest = widths.get(first..).unwrap_or_default();
        let total: f32 = rest.iter().sum();
        if total <= avail || rest.is_empty() {
            return (first, rest.to_vec());
        }
        let scale = avail / total;
        if rest.iter().all(|w| w * scale >= min) {
            return (first, rest.iter().map(|w| w * scale).collect());
        }
        if rest.len() == 1 {
            return (first, vec![avail.max(min)]);
        }
        first += 1;
    }
}

/// 窄窗下为预览区预留的宽度：占窗口宽度的 42%，且不低于 380 px。
#[must_use]
pub fn preview_reserve(window_w: f32) -> f32 {
    (window_w * 0.42).max(380.)
}

/// 面包屑中的单个槽位。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Crumb {
    Seg(usize),
    /// 折叠合并的中间层级（显示为 `…`）。
    More(Vec<usize>),
}

/// 为 `n` 级路径生成最多 `max`（≥ 3）个面包屑槽位：保留首段、中间折叠为 `…`，再接末尾若干段。
#[must_use]
pub fn crumbs(n: usize, max: usize) -> Vec<Crumb> {
    let max = max.max(3);
    if n <= max {
        return (0..n).map(Crumb::Seg).collect();
    }
    let tail = max - 2;
    let mut v = vec![Crumb::Seg(0), Crumb::More((1..n - tail).collect())];
    v.extend((n - tail..n).map(Crumb::Seg));
    v
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use vnab_core::browse::Loc;

    use super::*;

    fn item(name: &str, kind: ItemKind, size: u64, time: i64) -> Item {
        Item { name: name.into(), kind, size, count: None, time, loc: Loc::Path(PathBuf::from(name)), tag: vnab_core::browse::Tag::default() }
    }

    fn names(items: &[Item]) -> Vec<&str> {
        items.iter().map(|i| i.name.as_str()).collect()
    }

    #[test]
    fn natural_order() {
        let mut v = vec!["bg10", "bg2", "BG1", "12", "02", "01", "a", "b01.png", "b1.png"];
        v.sort_by(|a, b| natural_cmp(a, b));
        assert_eq!(v, ["01", "02", "12", "a", "b01.png", "b1.png", "BG1", "bg2", "bg10"]);
        assert_eq!(natural_cmp("x", "x"), Ordering::Equal);
        assert_eq!(natural_cmp("x9", "x10"), Ordering::Less);
        assert_eq!(natural_cmp("a", "ab"), Ordering::Less);
    }

    #[test]
    fn sorting_keeps_folders_first() {
        let mut v = vec![
            item("z.png", ItemKind::File, 10, 3),
            item("a10.ogg", ItemKind::File, 30, 1),
            item("a2.ogg", ItemKind::File, 20, 2),
            item("bgm.arc", ItemKind::Archive, 5, 0),
            item("save", ItemKind::Dir, 0, 0),
        ];
        sort_items(&mut v, Sort { key: SortKey::Name, desc: false });
        assert_eq!(names(&v), ["save", "bgm.arc", "a2.ogg", "a10.ogg", "z.png"]);
        sort_items(&mut v, Sort { key: SortKey::Name, desc: true });
        assert_eq!(names(&v), ["save", "bgm.arc", "z.png", "a10.ogg", "a2.ogg"]);
        sort_items(&mut v, Sort { key: SortKey::Size, desc: true });
        assert_eq!(names(&v), ["save", "bgm.arc", "a10.ogg", "a2.ogg", "z.png"]);
        sort_items(&mut v, Sort { key: SortKey::Date, desc: false });
        assert_eq!(names(&v), ["save", "bgm.arc", "a10.ogg", "a2.ogg", "z.png"]);
        sort_items(&mut v, Sort { key: SortKey::Kind, desc: false });
        assert_eq!(names(&v), ["save", "bgm.arc", "a2.ogg", "a10.ogg", "z.png"]);
    }

    #[test]
    fn filters() {
        let v = vec![item("BGM01.ogg", ItemKind::File, 0, 0), item("se01.ogg", ItemKind::File, 0, 0), item("bg01.png", ItemKind::File, 0, 0)];
        assert_eq!(filter_rows(&v, "bg"), [0, 2]);
        assert_eq!(filter_rows(&v, "01 ogg"), [0, 1]);
        assert_eq!(filter_rows(&v, ""), [0, 1, 2]);
        assert!(filter_rows(&v, "zzz").is_empty());
    }

    #[test]
    fn multi_selection() {
        let mut m = Marks::default();
        m.click(2, false, false, None);
        assert!(m.rows.is_empty());
        assert_eq!(m.targets(Some(2)), [2]);
        m.click(5, true, false, Some(2));
        assert_eq!(m.targets(Some(5)), [2, 5]);
        m.click(2, true, false, Some(5));
        assert_eq!(m.targets(Some(2)), [5]);
        // Shift 从锚点（上次 Ctrl 点击行）连选到当前行，并替换原有选区。
        m.click(7, false, true, Some(2));
        assert_eq!(m.targets(Some(7)), [2, 3, 4, 5, 6, 7]);
        m.click(0, false, false, Some(7));
        m.click(9, true, false, Some(0));
        // Ctrl+Shift 在保留已有选区的基础上追加范围。
        m.click(11, true, true, Some(9));
        assert_eq!(m.targets(None), [0, 9, 10, 11]);
        m.clear();
        assert!(m.targets(None).is_empty());
    }

    #[test]
    fn narrow_layout() {
        assert_eq!(fit_columns(&[260., 260.], 1000., COLUMN_MIN), (0, vec![260., 260.]));
        let (first, w) = fit_columns(&[260., 260.], 400., COLUMN_MIN);
        assert_eq!(first, 0);
        assert!(w.iter().all(|&x| (x - 200.).abs() < 0.01));
        let (first, w) = fit_columns(&[260., 260., 260.], 400., COLUMN_MIN);
        assert_eq!((first, w.len()), (1, 2), "hidden from the left");
        assert_eq!(fit_columns(&[260.], 100., COLUMN_MIN), (0, vec![COLUMN_MIN]));
        assert_eq!(fit_columns(&[], 100., COLUMN_MIN), (0, vec![]));
        assert!((preview_reserve(800.) - 380.).abs() < 0.01);
        assert!((preview_reserve(2000.) - 840.).abs() < 0.01);
    }

    #[test]
    fn breadcrumb_overflow() {
        assert_eq!(crumbs(3, 5), [Crumb::Seg(0), Crumb::Seg(1), Crumb::Seg(2)]);
        assert_eq!(crumbs(7, 5), [Crumb::Seg(0), Crumb::More(vec![1, 2, 3]), Crumb::Seg(4), Crumb::Seg(5), Crumb::Seg(6)]);
    }

    #[test]
    fn kinds() {
        assert_eq!(file_kind(r"bgm.arc\op.OGG"), FileKind::Audio);
        assert_eq!(file_kind("a.b/c"), FileKind::Other);
        assert!(prefetchable(&item("x.png", ItemKind::File, 10, 0)));
        assert!(prefetchable(&item("x.json", ItemKind::File, 10, 0)));
        assert!(prefetchable(&item("x.ini", ItemKind::File, 10, 0)));
        assert!(prefetchable(&item("x.txt", ItemKind::File, 10, 0)));
        assert!(prefetchable(&item("x.png", ItemKind::File, 2 << 20, 0)));
        assert!(!prefetchable(&item("x.png", ItemKind::File, (2 << 20) + 1, 0)));
        assert!(!prefetchable(&item("x.ogg", ItemKind::File, 10, 0)));
        assert!(!prefetchable(&item("x.png", ItemKind::File, 64 << 20, 0)));
        assert!(!prefetchable(&item("x.l2d", ItemKind::File, 10, 0)));
        for skip in ["a.ks", "a.tjs", "a.scn", "a.psb", "a.pimg", "a.dpak", "a.ybn", "a.cst", "a.fes", "a.dat"] {
            assert!(!prefetchable(&item(skip, ItemKind::File, 10, 0)), "{skip} must not prefetch");
        }
        let mut tagged_script = item("script.txt", ItemKind::File, 10, 0);
        tagged_script.tag.media = vnab_core::browse::Media::Script;
        assert!(!prefetchable(&tagged_script));
    }
}
