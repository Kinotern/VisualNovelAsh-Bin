//! 全局搜索的面板（Ctrl+F）：搜索框、范围（名字 / 内容 / 十六进制）、区分大小写，结果按文件分组、边搜边出，
//! 带进度、可停；点一处命中跳到那个文件并在预览里定位。搜的办法见 [`crate::search`]。

use std::sync::atomic::Ordering;

use crate::search::{FileHits, Progress, Query, Where};

use super::*;

/// 面板的状态。
pub struct Global {
    pub input: Entity<TextInput>,
    pub target_input: Entity<TextInput>,
    pub query: Query,
    pub results: Vec<FileHits>,
    /// 折起来的文件（结果的下标）。
    folded: HashSet<usize>,
    /// 缓存的平铺结果行（仅在新增命中、折叠 / 展开或清空时更新，渲染每帧零分配）。
    rows: Vec<Row>,
    pub id: u64,
    pub task: Option<Task>,
    pub progress: Arc<Progress>,
    /// 结束时的说明（出错、已停止）。
    pub status: Option<String>,
    pub scroll: UniformListScrollHandle,
    _subs: Vec<Subscription>,
}

/// 结果列表里的一行。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Row {
    File(usize),
    Hit(usize, usize),
    More(usize),
}

fn append_file_rows(out: &mut Vec<Row>, i: usize, f: &FileHits, folded: &HashSet<usize>) {
    out.push(Row::File(i));
    if !folded.contains(&i) {
        out.extend((0..f.hits.len()).map(|h| Row::Hit(i, h)));
        if f.more > 0 {
            out.push(Row::More(i));
        }
    }
}

fn build_rows(results: &[FileHits], folded: &HashSet<usize>) -> Vec<Row> {
    let mut out = Vec::new();
    for (i, f) in results.iter().enumerate() {
        append_file_rows(&mut out, i, f, folded);
    }
    out
}

impl Global {
    fn rows(&self) -> &[Row] {
        &self.rows
    }

    fn rebuild_rows(&mut self) {
        self.rows = build_rows(&self.results, &self.folded);
    }

    fn clear_results(&mut self) {
        self.results.clear();
        self.folded.clear();
        self.rows.clear();
    }

    fn push_hits(&mut self, hits: FileHits) {
        let i = self.results.len();
        append_file_rows(&mut self.rows, i, &hits, &self.folded);
        self.results.push(hits);
    }

    fn toggle_fold(&mut self, i: usize) {
        if !self.folded.remove(&i) {
            self.folded.insert(i);
        }
        self.rebuild_rows();
    }

    pub fn expand_all(&mut self) {
        if !self.folded.is_empty() {
            self.folded.clear();
            self.rebuild_rows();
        }
    }

    pub fn collapse_all(&mut self) {
        self.folded = (0..self.results.len()).collect();
        self.rebuild_rows();
    }

    fn running(&self) -> bool {
        self.task.is_some()
    }
}

/// 命中位置的写法。
fn place(w: &Where) -> String {
    match w {
        Where::Name => tr!("名字", "name").to_owned(),
        Where::Line { line, .. } => trf!("第 {} 行", "line {}", line + 1),
        Where::Offset { offset, form } => format!("0x{offset:08X} · {form}"),
    }
}

impl Browser {
    /// Ctrl+F：打开（已开着就把焦点放回搜索框）。
    pub(super) fn on_global_find(&mut self, _: &GlobalFind, window: &mut Window, cx: &mut Context<Self>) {
        if self.global.is_none() {
            let input = cx.new(|cx| TextInput::new(tr!("搜索当前游戏：名字、文本、反汇编、十六进制", "Search the game: names, text, disassembly, hex"), cx));
            let target_input = cx.new(|cx| {
                TextInput::new(tr!("搜索对象筛选（正则，如 \\.tlg$ 或 ^scenario/）", "Target filter (regex, e.g. \\.tlg$ or ^scenario/)"), cx).compact()
            });
            let sub_q = cx.subscribe_in(&input, window, |this, inp, ev: &InputEvent, window, cx| match ev {
                InputEvent::Changed(t) => {
                    let inp = this.global.as_mut().map(|g| {
                        g.query.text.clone_from(t);
                        g.input.clone()
                    });
                    if let Some(i) = inp {
                        i.update(cx, |e, cx| e.set_invalid(false, cx));
                    }
                }
                InputEvent::Submitted(_) => this.start_search(cx),
                InputEvent::Dismissed => {
                    this.close_search(cx);
                    window.focus(&this.focus);
                }
                InputEvent::ContextMenu(pos) => this.open_text_input_menu(inp.clone(), *pos, cx),
            });
            let sub_t = cx.subscribe_in(&target_input, window, |this, inp, ev: &InputEvent, window, cx| match ev {
                InputEvent::Changed(t) => {
                    let inp = this.global.as_mut().map(|g| {
                        g.query.target.clone_from(t);
                        g.target_input.clone()
                    });
                    if let Some(i) = inp {
                        i.update(cx, |e, cx| e.set_invalid(false, cx));
                    }
                }
                InputEvent::Submitted(_) => this.start_search(cx),
                InputEvent::Dismissed => {
                    this.close_search(cx);
                    window.focus(&this.focus);
                }
                InputEvent::ContextMenu(pos) => this.open_text_input_menu(inp.clone(), *pos, cx),
            });
            self.global = Some(Global {
                input,
                target_input,
                query: Query::default(),
                results: Vec::new(),
                folded: HashSet::new(),
                rows: Vec::new(),
                id: 0,
                task: None,
                progress: Arc::new(Progress::default()),
                status: None,
                scroll: UniformListScrollHandle::new(),
                _subs: vec![sub_q, sub_t],
            });
        }
        if let Some(g) = &self.global {
            window.focus(&g.input.read(cx).focus_handle(cx));
        }
        cx.notify();
    }

    pub fn close_search(&mut self, cx: &mut Context<Self>) {
        if let Some(g) = self.global.take()
            && let Some(t) = g.task
        {
            t.cancel();
        }
        cx.notify();
    }

    fn stop_search(&mut self) {
        if let Some(t) = self.global.as_ref().and_then(|g| g.task.as_ref()) {
            t.cancel();
        }
    }

    /// 开始搜（回车、点“搜索”）：停掉上一次，清空结果，后台线程里走一遍当前游戏。
    pub fn start_search(&mut self, cx: &mut Context<Self>) {
        self.stop_search();
        let Some(game) = self.current_game() else {
            if let Some(g) = &mut self.global {
                g.status = Some(tr!("先打开一个游戏", "Open a game first").to_owned());
            }
            cx.notify();
            return;
        };
        self.next_id += 1;
        let id = self.next_id;
        let settings = self.settings.clone();
        let Some(g) = &mut self.global else { return };
        let q_input = g.input.clone();
        let t_input = g.target_input.clone();
        let q_check = g.query.clone();
        if q_check.text.trim().is_empty() && q_check.target.trim().is_empty() {
            return;
        }
        if !q_check.text.trim().is_empty() && !(q_check.names || q_check.content || q_check.hex) {
            return;
        }
        q_input.update(cx, |e, cx| e.set_invalid(false, cx));
        t_input.update(cx, |e, cx| e.set_invalid(false, cx));
        if q_check.regex
            && !q_check.text.trim().is_empty()
            && let Err(e) = crate::search::compile_query_regex(&q_check.text, q_check.case)
        {
            q_input.update(cx, |el, cx| el.set_invalid(true, cx));
            if let Some(g) = &mut self.global {
                g.status = Some(format!("{e:#}"));
            }
            cx.notify();
            return;
        }
        if q_check.target_regex
            && !q_check.target.trim().is_empty()
            && let Err(e) = crate::search::compile_target_regex(q_check.target.trim(), q_check.case)
        {
            t_input.update(cx, |el, cx| el.set_invalid(true, cx));
            if let Some(g) = &mut self.global {
                g.status = Some(format!("{e:#}"));
            }
            cx.notify();
            return;
        }
        if !q_check.text.trim().is_empty() && q_check.hex && !q_check.content && !q_check.names && crate::search::parse_hex(&q_check.text).is_none() {
            q_input.update(cx, |el, cx| el.set_invalid(true, cx));
            if let Some(g) = &mut self.global {
                g.status = Some(tr!("不是十六进制（例：4A 4B 或 4a4b）", "Not hex (e.g. 4A 4B or 4a4b)").to_owned());
            }
            cx.notify();
            return;
        }
        let Some(g) = &mut self.global else { return };
        let task = Task::silent();
        g.id = id;
        g.task = Some(task.clone());
        g.clear_results();
        g.status = None;
        g.progress = Arc::new(Progress::default());
        let (q, progress, tx) = (g.query.clone(), g.progress.clone(), self.tx.clone());
        std::thread::spawn(move || {
            let starts = crate::search::starts(&game, settings.virtual_paths);
            let send = |hits: FileHits| {
                let _ = tx.send(Event::Found { id, hits });
            };
            let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| crate::search::run(starts, Some(game), &settings, &q, &progress, &task, &send)))
                .unwrap_or_else(|_| Err(anyhow::anyhow!("{}", tr!("搜索时发生内部错误（panic）", "Internal error while searching (panic)"))));
            let cancelled = task.is_cancelled() || r.as_ref().err().is_some_and(vnab_core::task::is_cancelled);
            // 走的时候读不了的项：记在任务里，结束时一起说。
            let failed = task.errors();
            let error = match r {
                Err(e) if !cancelled => Some(format!("{e:#}")),
                _ if !failed.is_empty() => {
                    Some(trf!("{} 无法读取，已跳过", "{} could not be read and were skipped", vnab_core::log::items(failed.len(), "项", "items")))
                }
                _ => None,
            };
            let _ = tx.send(Event::SearchEnded { id, error, cancelled });
        });
        cx.notify();
    }

    pub(super) fn search_found(&mut self, id: u64, hits: FileHits) {
        if let Some(g) = self.global.as_mut().filter(|g| g.id == id) {
            g.push_hits(hits);
        }
    }

    pub(super) fn search_ended(&mut self, id: u64, error: Option<String>, cancelled: bool) {
        let Some(g) = self.global.as_mut().filter(|g| g.id == id) else { return };
        g.task = None;
        let files = g.progress.files.load(Ordering::Relaxed);
        let mut s = if cancelled {
            tr!("已停止", "Stopped").to_owned()
        } else {
            trf!(
                "看了 {}，{} 有命中",
                "Searched {}; {} with hits",
                vnab_core::log::items(files, "个文件", "files"),
                vnab_core::log::items(g.results.len(), "个", "files")
            )
        };
        if let Some(e) = error {
            s = format!("{s} — {e}");
        }
        g.status = Some(s);
    }

    /// 右侧的搜索面板。
    pub(super) fn search_panel(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some(g) = &self.global else { return div().into_any_element() };
        let q = &g.query;
        let flag = |id: &'static str, label: &'static str, on: bool, set: fn(&mut Query)| {
            chip(id, label, on).on_click(cx.listener(move |this, _, _, cx| {
                if let Some(g) = &mut this.global {
                    set(&mut g.query);
                }
                cx.notify();
            }))
        };
        let files = g.progress.files.load(Ordering::Relaxed);
        let status = if g.running() {
            let cur = g.progress.current.lock().map(|c| c.clone()).unwrap_or_default();
            trf!(
                "搜索中… 看了 {}，{} 有命中 — {}",
                "Searching… {} looked at, {} with hits — {}",
                vnab_core::log::count(files),
                vnab_core::log::count(g.results.len()),
                vnab_core::text::truncate_start(&cur, 40)
            )
        } else {
            g.status.clone().unwrap_or_else(|| tr!("回车开始搜索", "Press Enter to search").to_owned())
        };
        let n = g.rows().len();
        let list = crate::scrollbar::list(
            "search-results",
            n,
            &g.scroll,
            cx.processor(move |this, range: std::ops::Range<usize>, _w, cx| {
                let mut out = Vec::new();
                let Some(g) = &this.global else { return out };
                let rows = g.rows();
                for r in range {
                    let Some(row) = rows.get(r) else { continue };
                    let el = match *row {
                        Row::File(i) => {
                            let Some(f) = g.results.get(i) else { continue };
                            let count = f.hits.len() + f.more;
                            let mark = if g.folded.contains(&i) { "▸" } else { "▾" };
                            let shown_copy = f.shown.clone();
                            let can_fold = !g.results.is_empty();
                            div()
                                .id(("sr", r))
                                .h(px(ROW_H))
                                .px(px(6.))
                                .flex()
                                .items_center()
                                .gap_2()
                                .cursor_pointer()
                                .hover(|s| s.bg(rgba(hover())))
                                .text_size(px(12.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(div().text_color(rgb(tertiary())).child(mark))
                                .child(div().flex_1().min_w_0().overflow_hidden().whitespace_nowrap().text_ellipsis().child(f.shown.clone()))
                                .child(div().text_size(px(11.)).text_color(rgb(tertiary())).child(vnab_core::log::count(count)))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    if let Some(g) = &mut this.global {
                                        g.toggle_fold(i);
                                    }
                                    cx.notify();
                                }))
                                .on_mouse_down(
                                    MouseButton::Right,
                                    cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                                        cx.stop_propagation();
                                        let model = crate::menu::registry::build_search_result_menu(crate::menu::SearchHitMenu {
                                            shown_path: shown_copy.clone(),
                                            line_text: None,
                                            jump: None,
                                            can_fold,
                                        });
                                        this.open_context_menu("search-menu", crate::menu::MenuAnchor::Cursor(ev.position), model, cx);
                                    }),
                                )
                        }
                        Row::Hit(i, h) => {
                            let Some((f, w)) = g.results.get(i).and_then(|f| f.hits.get(h).map(|w| (f, w))) else { continue };
                            let text = match w {
                                Where::Line { text, .. } => text.clone(),
                                Where::Name => f.chain.last().cloned().unwrap_or_default(),
                                Where::Offset { .. } => String::new(),
                            };
                            let (chain, key, at) = (f.chain.clone(), f.key.clone(), w.clone());
                            let (chain_r, key_r, at_r) = (chain.clone(), key.clone(), at.clone());
                            let shown_r = f.shown.clone();
                            let line_r = (!text.is_empty()).then(|| text.clone());
                            let can_fold = !g.results.is_empty();
                            div()
                                .id(("sr", r))
                                .h(px(ROW_H))
                                .pl(px(26.))
                                .pr(px(6.))
                                .flex()
                                .items_center()
                                .gap_2()
                                .cursor_pointer()
                                .hover(|s| s.bg(rgba(hover())))
                                .text_size(px(12.))
                                .child(div().flex_none().text_color(rgb(accent_text())).font_family(MONO_FONT).child(place(w)))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .overflow_hidden()
                                        .whitespace_nowrap()
                                        .text_ellipsis()
                                        .text_color(rgb(secondary()))
                                        .child(crate::preview::tabs::ExpandedLine::from_owned(text).text),
                                )
                                .on_click(cx.listener(move |this, _, _, cx| this.jump_to(&chain, key.clone(), at.clone(), cx)))
                                .on_mouse_down(
                                    MouseButton::Right,
                                    cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                                        cx.stop_propagation();
                                        let model = crate::menu::registry::build_search_result_menu(crate::menu::SearchHitMenu {
                                            shown_path: shown_r.clone(),
                                            line_text: line_r.clone(),
                                            jump: Some((chain_r.clone(), key_r.clone(), at_r.clone())),
                                            can_fold,
                                        });
                                        this.open_context_menu("search-menu", crate::menu::MenuAnchor::Cursor(ev.position), model, cx);
                                    }),
                                )
                        }
                        Row::More(i) => {
                            let more = g.results.get(i).map_or(0, |f| f.more);
                            div().id(("sr", r)).h(px(ROW_H)).pl(px(26.)).flex().items_center().text_size(px(11.5)).text_color(rgb(tertiary())).child(trf!(
                                "另外 {} 处没有列出",
                                "{} more not listed",
                                vnab_core::log::count(more)
                            ))
                        }
                    };
                    out.push(el);
                }
                out
            }),
        )
        .flex_1()
        .pr(px(crate::scrollbar::GUTTER));
        let running = g.running();
        deferred(
            div()
                .id("search-panel")
                .absolute()
                .top(px(42.))
                .right_0()
                .bottom_0()
                .w(px(460.))
                .flex()
                .flex_col()
                .bg(rgb(panel()))
                .border_l_1()
                .border_color(rgb(border()))
                .shadow_lg()
                .occlude()
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_2()
                        .p(px(10.))
                        .border_b_1()
                        .border_color(rgb(border()))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_2()
                                .child(div().flex_1().font_weight(FontWeight::SEMIBOLD).child(tr!("全局搜索", "Search the game")))
                                .child(button("search-close", "✕", false, true).on_click(cx.listener(|this, _, _, cx| this.close_search(cx)))),
                        )
                        .child(g.input.clone())
                        .child(
                            div().flex().items_center().gap_1().child(div().flex_1().min_w_0().child(g.target_input.clone())).child(
                                flag("sf-target-regex", tr!("对象正则", "Target .*"), q.target_regex, |q| q.target_regex = !q.target_regex)
                                    .h(px(20.))
                                    .px(px(6.))
                                    .text_size(px(11.))
                                    .tooltip(move |_, cx| {
                                        tip(
                                            tr!(
                                                "开启：按正则筛选要搜索的文件路径/名称（如 \\.tlg$、^scenario/）；关闭：按普通文字包含筛选",
                                                "On: filter target file paths/names with regex (e.g. \\.tlg$, ^scenario/); off: plain substring filter"
                                            ),
                                            cx,
                                        )
                                    }),
                            ),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_wrap()
                                .items_center()
                                .gap_1()
                                .child(flag("sf-names", tr!("名字", "Names"), q.names, |q| q.names = !q.names))
                                .child(flag("sf-content", tr!("内容", "Content"), q.content, |q| q.content = !q.content))
                                .child(flag("sf-hex", tr!("十六进制", "Hex"), q.hex, |q| q.hex = !q.hex))
                                .child(flag("sf-case", tr!("区分大小写", "Match case"), q.case, |q| q.case = !q.case))
                                .child(flag("sf-regex", tr!("正则", "Regex"), q.regex, |q| q.regex = !q.regex).tooltip(move |_, cx| {
                                    tip(
                                        tr!(
                                            "把搜索字符串按正则表达式匹配文件名和文本/反汇编内容",
                                            "Match the search query as a regular expression against file names and text/disassembly"
                                        ),
                                        cx,
                                    )
                                }))
                                .child(div().flex_1())
                                .child(if running {
                                    button("search-stop", tr!("停止", "Stop"), false, true).on_click(cx.listener(|this, _, _, cx| {
                                        this.stop_search();
                                        cx.notify();
                                    }))
                                } else {
                                    button("search-go", tr!("搜索", "Search"), true, true).on_click(cx.listener(|this, _, _, cx| this.start_search(cx)))
                                }),
                        )
                        .child(div().text_size(px(11.5)).text_color(rgb(secondary())).child(status)),
                )
                .child(list),
        )
        .with_priority(Z_SEARCH)
        .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::{FileHits, HashSet, Row, Where, append_file_rows, build_rows};

    fn sample(key: &str, hits: usize, more: usize) -> FileHits {
        FileHits { chain: vec!["root".into(), key.into()], shown: key.into(), key: key.into(), hits: (0..hits).map(|_| Where::Name).collect(), more }
    }

    #[test]
    fn incremental_and_folded_rows_match_full_rebuild() {
        let mut results = Vec::new();
        let mut folded = HashSet::new();
        let mut cached = Vec::new();

        let f0 = sample("a.txt", 2, 0);
        append_file_rows(&mut cached, 0, &f0, &folded);
        results.push(f0);

        let f1 = sample("b.txt", 1, 5);
        append_file_rows(&mut cached, 1, &f1, &folded);
        results.push(f1);

        assert_eq!(cached, [Row::File(0), Row::Hit(0, 0), Row::Hit(0, 1), Row::File(1), Row::Hit(1, 0), Row::More(1)]);
        assert_eq!(cached, build_rows(&results, &folded));

        folded.insert(0);
        assert_eq!(build_rows(&results, &folded), [Row::File(0), Row::File(1), Row::Hit(1, 0), Row::More(1)]);

        folded.insert(1);
        assert_eq!(build_rows(&results, &folded), [Row::File(0), Row::File(1)]);
    }
}
