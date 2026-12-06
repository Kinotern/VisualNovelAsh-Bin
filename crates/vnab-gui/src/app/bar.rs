//! 顶栏排布计算：按窗口宽度决定次要按钮折叠时机及地址栏可显示列宽。纯计算、不依赖 GPUI，
//! 单元测试覆盖 1280 / 1600 / 1920 等宽度：按钮固定不收缩、当前游戏操作独立成组，窄屏优先完整保留末级目录名。

/// 顶栏字号下一个显示列（`vnab_core::text::width`：汉字、假名 2 列）大约多宽。
pub const PX_PER_COL: f32 = 6.8;
/// 按钮左右的内边距之和。
const BUTTON_PAD: f32 = 20.;
/// 相邻元素的间距。
const GAP: f32 = 8.;
/// 只有图标的按钮。
const ICON_W: f32 = 30.;
/// 游戏目录至少要留这么宽（再窄就把次要按钮收进“更多 ▾”）。
const PATH_MIN: f32 = 180.;

/// 一个文字按钮大约多宽。
#[must_use]
pub fn button_w(label: &str) -> f32 {
    vnab_core::text::width(label) as f32 * PX_PER_COL + BUTTON_PAD
}

/// 顶栏上的文字（按当前界面语言）。
pub struct Labels<'a> {
    /// 左边：打开文件夹…、文件…
    pub left: &'a [&'a str],
    /// 当前游戏一组里固定显示的：引擎名、工具 ▾。
    pub game_fixed: &'a [&'a str],
    /// 当前游戏一组里放不下时收进“更多 ▾”的：立绘查看器、导出移植数据包。
    pub game_extra: &'a [&'a str],
    /// “更多 ▾”。
    pub more: &'a str,
    /// 右边的全局按钮：导出…、搜索、控制台、虚拟路径、设置、EN。
    pub right: &'a [&'a str],
}

/// 全局任务进度（右边按钮组前面）最多写这么多列；放不下时先缩到 [`PROGRESS_MIN`]，再不行只剩进度条。
pub const PROGRESS_COLS: usize = 26;
const PROGRESS_MIN: usize = 8;
/// 全局任务进度里的小进度条和它的间距。
const PROGRESS_BAR: f32 = 48.;
/// 地址栏在编辑时至少要这么宽（不够就把次要按钮收进“更多 ▾”、缩短任务进度）。
const EDIT_MIN: f32 = 320.;

/// 排布的结果。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Layout {
    /// 立绘查看器、导出移植数据包收进“更多 ▾”。
    pub compact: bool,
    /// 地址栏（有游戏时是游戏一组里的路径）最多显示多少列（中间省略，文件夹名优先保留）。
    pub path_cols: usize,
    /// 全局任务进度的文字最多多少列；0 = 只画进度条（没有任务时不出现）。
    pub progress_cols: usize,
    /// 全局任务进度画不画（地址栏编辑时实在放不下就先不画，编辑完回来）。
    pub progress_shown: bool,
    /// 游戏一组的按钮（工具 ▾、立绘查看器、导出移植数据包 / 更多 ▾）画不画：地址栏编辑时实在放不下就先收起。
    pub game_buttons: bool,
    /// 各部分加起来用掉的宽度（测试查不超出窗口）。
    pub used: f32,
}

fn progress_w(cols: usize) -> f32 {
    if cols == 0 { PROGRESS_BAR + GAP } else { cols as f32 * PX_PER_COL + BUTTON_PAD + PROGRESS_BAR + GAP }
}

/// 窗口宽 `width` 时怎么排。`game`：有当前游戏一组（读取中也算）；`progress`：全局任务进度的文字（没有运行的任务是 None）；
/// `editing`：地址栏正在输入（要更宽）。
#[must_use]
pub fn layout(width: f32, labels: &Labels<'_>, game: bool, progress: Option<&str>, editing: bool) -> Layout {
    let sum = |list: &[&str]| list.iter().map(|l| button_w(l) + GAP).sum::<f32>();
    // ⌂、‹ 两个图标按钮，光暗一个；左右内边距 20，三条固定分隔线（有游戏时多一条）。
    let mut fixed = ICON_W * 3. + GAP * 3. + 20. + 3. * (1. + GAP) + sum(labels.left) + sum(labels.right);
    if game {
        // 游戏一组：外框的内边距和间距，多出的一条分隔线，引擎名。
        fixed += 16. + (1. + GAP) + sum(labels.game_fixed.get(..1).unwrap_or_default());
    }
    let need = if editing { EDIT_MIN } else { PATH_MIN };
    let full_cols = progress.map_or(0, |p| vnab_core::text::width(p).min(PROGRESS_COLS));
    let tools = if game { sum(labels.game_fixed.get(1..).unwrap_or_default()) } else { 0. };
    let extra = if game { sum(labels.game_extra) } else { 0. };
    let more = if game { button_w(labels.more) + GAP } else { 0. };
    let shown = progress.is_some();
    // 依次试：都放下；次要按钮收起；任务进度缩短；只剩进度条；窄屏或编辑时先隐藏进度与游戏按钮。
    let mut tries = vec![Layout { compact: false, path_cols: 0, progress_cols: full_cols, progress_shown: shown, game_buttons: true, used: 0. }];
    let base = tries[0];
    if game {
        tries.push(Layout { compact: true, ..base });
    }
    if shown {
        tries.push(Layout { compact: game, progress_cols: full_cols.min(PROGRESS_MIN), ..base });
        tries.push(Layout { compact: game, progress_cols: 0, ..base });
    }
    tries.push(Layout { compact: game, progress_cols: 0, progress_shown: false, ..base });
    if game {
        tries.push(Layout { compact: true, progress_cols: 0, progress_shown: false, game_buttons: false, ..base });
    }
    let used = |l: &Layout| {
        let buttons = match (l.game_buttons, l.compact) {
            (false, _) => 0.,
            (true, true) => tools + more,
            (true, false) => tools + extra,
        };
        fixed + buttons + if l.progress_shown { progress_w(l.progress_cols) } else { 0. }
    };
    let room = |u: f32| ((width - u) / PX_PER_COL).max(0.) as usize;
    for t in &tries {
        let u = used(t);
        if width - u >= need {
            return Layout { path_cols: room(u), used: u + room(u) as f32 * PX_PER_COL, ..*t };
        }
    }
    let t = tries.last().copied().unwrap_or(base);
    let u = used(&t);
    let path_cols = room(u).max(12);
    Layout { path_cols, used: u + path_cols as f32 * PX_PER_COL, ..t }
}
/// 游戏目录在顶栏上的样子：放得下就整个写；放不下时文件夹名（最后一段）整个留着，前面的部分中间省略；连文件夹名都放不下时
/// 文件夹名中间省略。全路径在悬停提示里。
#[must_use]
pub fn short_path(path: &str, cols: usize) -> String {
    use vnab_core::text::{truncate_middle, width};
    if width(path) <= cols {
        return path.to_owned();
    }
    let (parent, name) = match path.trim_end_matches(['\\', '/']).rfind(['\\', '/']) {
        Some(i) => (&path[..=i], &path[i + 1..]),
        None => ("", path),
    };
    let name_w = width(name);
    // 前面至少留 “G:\…\” 这么几列才值得写。
    if parent.is_empty() || name_w + 6 > cols {
        return truncate_middle(name, cols);
    }
    format!("{}{name}", truncate_middle(parent, cols - name_w))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn zh() -> Labels<'static> {
        Labels {
            left: &["打开文件夹…", "文件…"],
            game_fixed: &["SampleVN", "工具 ▾"],
            game_extra: &["立绘查看器", "导出移植数据包"],
            more: "更多 ▾",
            right: &["导出…", "搜索", "控制台", "虚拟路径", "设置", "EN"],
        }
    }

    fn en() -> Labels<'static> {
        Labels {
            left: &["Open folder…", "File…"],
            game_fixed: &["SampleVN", "Tools ▾"],
            game_extra: &["Character viewer", "Export port package"],
            more: "More ▾",
            right: &["Export…", "Search", "Console", "Virtual paths", "Settings", "中"],
        }
    }

    const PATH: &str = r"D:\Games\Demo\Sub\Dir1\05#Sample_novel_alpha";

    #[test]
    fn common_widths() {
        // 1920 / 1600 宽下全部按钮与完整游戏目录均可完整显示。
        for w in [1920., 1600.] {
            let l = layout(w, &zh(), true, None, false);
            assert!(!l.compact, "{w}");
            assert_eq!(short_path(PATH, l.path_cols), PATH, "{w}");
        }
        // 1280：中文也放得下（游戏目录短一些，文件夹名完整）。
        let l = layout(1280., &zh(), true, None, false);
        let shown = short_path(PATH, l.path_cols);
        assert!(shown.ends_with("05#Sample_novel_alpha"), "{l:?} {shown}");
        // 英文的按钮长：1280 时立绘查看器、导出移植数据包收进“更多 ▾”，游戏目录照样留得下文件夹名。
        let l = layout(1280., &en(), true, None, false);
        assert!(l.compact, "{l:?}");
        assert!(short_path(PATH, l.path_cols).ends_with("05#Sample_novel_alpha"));
        // 没有游戏时也有地址栏（显示当前栏的目录）。
        assert!(layout(1280., &en(), false, None, false).path_cols > 60);
    }

    /// 有全局任务进度、地址栏在编辑时，1280 / 1600 / 1920 宽都不重叠（加起来不超出窗口），地址栏编辑时够宽，
    /// 任务进度的文字放得下就整个写。
    #[test]
    fn progress_and_editing_fit() {
        let progress = "找文件名 49% +2";
        for labels in [zh(), en()] {
            for w in [1280., 1600., 1920.] {
                for game in [true, false] {
                    for editing in [false, true] {
                        for p in [None, Some(progress)] {
                            let l = layout(w, &labels, game, p, editing);
                            assert!(l.used <= w + 0.5, "{w} game={game} editing={editing} {p:?}: {l:?}");
                            let min = if editing { EDIT_MIN } else { PATH_MIN };
                            assert!(l.path_cols as f32 * PX_PER_COL >= min - PX_PER_COL, "{w} {l:?}");
                            if p.is_none() {
                                assert_eq!(l.progress_cols, 0);
                            }
                        }
                    }
                }
            }
            // 1920 宽：都放得下，进度整个写、次要按钮不收。
            let l = layout(1920., &labels, true, Some(progress), true);
            assert!(!l.compact && l.progress_cols == vnab_core::text::width(progress), "{l:?}");
        }
        // 英文 1280 宽在编辑时：次要按钮收起，进度缩短，地址栏照样够宽。
        let l = layout(1280., &en(), true, Some(progress), true);
        assert!(l.compact, "{l:?}");
        // 窄屏（840 宽）自动折叠次要游戏按钮与进度文字，保留路径栏可读。
        let narrow = layout(840., &en(), true, Some(progress), false);
        assert!(narrow.compact && !narrow.game_buttons && narrow.path_cols >= 12, "{narrow:?}");
    }

    #[test]
    fn paths_keep_the_folder_name() {
        assert_eq!(short_path(PATH, 100), PATH);
        let s = short_path(PATH, 30);
        assert!(s.ends_with(r"\05#Sample_novel_alpha") && s.starts_with("D:") && s.contains('…'), "{s}");
        assert!(vnab_core::text::width(&s) <= 30);
        // 连文件夹名都放不下：文件夹名中间省略。
        let s = short_path(PATH, 12);
        assert!(vnab_core::text::width(&s) <= 12 && s.contains('…') && s.ends_with("alpha"), "{s}");
    }
}
