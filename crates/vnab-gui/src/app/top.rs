//! 顶栏：左边是浏览（起始位置、上一层、打开）；中间是地址栏——有当前游戏时它在一个带边框的框里，和引擎名、工具 ▾、
//! 立绘查看器、导出移植数据包放在一起（[`Browser::game_shell`]：识别出是游戏就显示，打开完成之前按钮灰着）；右边先是
//! 全局任务进度（[`Browser::global_progress`]，点它展开控制台），再是全局的按钮（导出、搜索、控制台 | 虚拟路径、光暗 | 设置、语言）。
//! 窄的时候怎么排见 [`bar::layout`]。地址栏的行为见 [`address`]。

use super::*;

/// 地址栏的状态。
pub struct AddressBar {
    pub input: Entity<TextInput>,
    pub editing: bool,
    /// 输入框里现在的字。
    pub text: String,
    /// 走不通的原因（输入框下面红字）。
    pub error: Option<String>,
    /// 正在后台走这条路。
    pub busy: Option<Task>,
    resolve_req: u64,
    suggest_req: u64,
    /// 补全：目录的写法、各项、↑↓ 选着的那一项。
    pub base: String,
    pub suggestions: Vec<address::Suggestion>,
    pub pick: Option<usize>,
    pub scroll: ScrollHandle,
    /// 转过去了，下一帧把键盘焦点还给浏览器（输入框不画了）。
    refocus: bool,
}

impl AddressBar {
    pub fn new(input: Entity<TextInput>) -> Self {
        Self {
            input,
            editing: false,
            text: String::new(),
            error: None,
            busy: None,
            resolve_req: 0,
            suggest_req: 0,
            base: String::new(),
            suggestions: Vec::new(),
            pick: None,
            scroll: ScrollHandle::new(),
            refocus: false,
        }
    }
}

/// 当前游戏一组的状态。
pub enum GameState {
    Ready(Arc<dyn Game>),
    /// 认出了，还在打开（读封包索引……）。
    Loading,
    /// 打开失败或取消了：原因。
    Failed(String),
}

/// 当前游戏一组显示的东西：引擎名、状态。
pub struct GameShell {
    pub name: &'static str,
    pub state: GameState,
}

/// 补全下拉最多列多少项。
const SUGGEST_MAX: usize = 50;

impl Browser {
    /// 当前游戏一组：最里面一栏的游戏；还没打开完的用列出时认出来的引擎和目录（[`Event::Identified`]）。
    pub fn game_shell(&self) -> Option<GameShell> {
        for c in self.columns.iter().rev() {
            if let Some(g) = &c.game {
                let state = if self.background_of(g).is_some() { GameState::Loading } else { GameState::Ready(g.clone()) };
                return Some(GameShell { name: g.engine().name(), state });
            }
            if let Some((engine, _)) = &c.shell {
                let state = if c.loading {
                    GameState::Loading
                } else if let Some(e) = &c.error {
                    GameState::Failed(e.clone())
                } else {
                    continue;
                };
                return Some(GameShell { name: engine.name(), state });
            }
        }
        None
    }

    /// 全局任务进度：控制台里第一个运行中的任务，没有时是还没显示成任务的列出（读了不到 400 ms 的）。
    /// （标题、进度、开始的时间、一共几个在运行）
    pub fn global_progress(&self) -> Option<(String, vnab_core::task::Progress, Instant, usize)> {
        let mut running: Vec<(String, &Task, Instant)> =
            self.console.tasks.iter().filter(|t| t.ended.is_none()).map(|t| (t.title.clone(), &t.task, t.started)).collect();
        running.extend(self.columns.iter().filter(|c| c.loading && c.job.is_none()).map(|c| (trf!("读取 {}", "Read {}", c.title), &c.task, c.list_started)));
        let n = running.len();
        let (title, task, started) = running.into_iter().next()?;
        Some((title, task.snapshot(), started, n))
    }

    /// 地址栏显示的位置：最后一栏（最后一个磁盘位置 + 后面各栏的名字）；只有起始位置那一栏时是空的。
    pub fn current_address(&self) -> String {
        let last = self.columns.len().saturating_sub(1);
        let Some(k) = (1..=last).rev().find(|&d| matches!(self.columns.get(d).and_then(|c| c.loc.as_ref()), Some(Loc::Path(_)))) else {
            return String::new();
        };
        let Some(Some(Loc::Path(p))) = self.columns.get(k).map(|c| c.loc.as_ref()) else { return String::new() };
        let names: Vec<&str> = self.columns.iter().skip(k + 1).map(|c| c.title.as_str()).collect();
        address::join(p, &names)
    }

    /// 点地址栏、Ctrl+L、Alt+D：变成输入框，完整路径全选。
    pub fn start_address(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.current_address();
        let a = &mut self.address;
        a.editing = true;
        a.error = None;
        if let Some(t) = a.busy.take() {
            t.cancel();
        }
        a.suggestions.clear();
        a.pick = None;
        a.text.clone_from(&text);
        a.input.update(cx, |i, cx| {
            i.set_text(text, cx);
            i.select_all_text(cx);
        });
        window.focus(&self.address.input.focus_handle(cx));
        cx.notify();
    }

    /// Esc、失焦：恢复成显示位置，停下还在走的路。
    pub fn cancel_address(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let a = &mut self.address;
        if !a.editing {
            return;
        }
        a.editing = false;
        a.error = None;
        if let Some(t) = a.busy.take() {
            t.cancel();
        }
        a.resolve_req += 1;
        a.suggest_req += 1;
        a.suggestions.clear();
        a.pick = None;
        if a.input.focus_handle(cx).is_focused(window) {
            window.focus(&self.focus);
        }
        cx.notify();
    }

    /// 输入框里的字变了：取消旧的解析请求，重新补全（`suggest`；↑↓ 选补全项时不重新补全）。
    pub fn address_changed(&mut self, text: String, suggest: bool, cx: &mut Context<Self>) {
        let a = &mut self.address;
        if !a.editing {
            return;
        }
        if let Some(t) = a.busy.take() {
            t.cancel();
            a.resolve_req += 1;
        }
        a.text.clone_from(&text);
        a.error = None;
        if suggest {
            a.pick = None;
            a.scroll.set_offset(point(px(0.), px(0.)));
            a.suggest_req += 1;
            let (req, tx) = (a.suggest_req, self.tx.clone());
            std::thread::spawn(move || {
                let (base, list) = address::suggest(&text, SUGGEST_MAX);
                let _ = tx.send(Event::Suggested { req, base, list });
            });
        }
        cx.notify();
    }

    pub(super) fn address_suggested(&mut self, req: u64, base: String, list: Vec<address::Suggestion>) {
        let a = &mut self.address;
        if req == a.suggest_req && a.editing {
            a.base = base;
            a.suggestions = list;
        }
    }

    /// 回车：在后台把路走一遍，走通了才跳。
    pub fn submit_address(&mut self, text: String, cx: &mut Context<Self>) {
        if !self.address.editing || self.address.busy.is_some() {
            return;
        }
        let task = Task::silent();
        let a = &mut self.address;
        a.busy = Some(task.clone());
        a.error = None;
        a.suggestions.clear();
        a.suggest_req += 1;
        a.resolve_req += 1;
        let (req, tx, roots, settings) = (a.resolve_req, self.tx.clone(), self.settings.roots.clone(), self.settings.clone());
        std::thread::spawn(move || {
            let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| address::resolve(&text, &roots, &settings, &task)))
                .unwrap_or_else(|_| Err(anyhow::anyhow!("{}", tr!("解析路径时发生内部错误（panic）", "Internal error while resolving path (panic)"))));
            let _ = tx.send(Event::Resolved { req, result: r.map_err(|e| format!("{e:#}")) });
        });
        cx.notify();
    }

    pub(super) fn address_resolved(&mut self, req: u64, result: Result<address::Route, String>, cx: &mut Context<Self>) {
        let a = &mut self.address;
        if req != a.resolve_req || !a.editing {
            return;
        }
        a.busy = None;
        match result {
            Err(e) => a.error = Some(e),
            Ok(route) => {
                a.editing = false;
                a.refocus = true;
                self.guard(cx, move |this, cx| this.go_route(route, cx));
            }
        }
        cx.notify();
    }

    /// 照走通的路一栏一栏点进去（每一栏列出后选下一项，[`Browser::listed`]）。
    fn go_route(&mut self, route: address::Route, cx: &mut Context<Self>) {
        if route.new_root {
            self.settings.add_root(route.root.clone());
            self.save_settings();
            self.reload_roots();
        }
        let Some(row) = self.root_row(&route.root) else { return };
        if self.active == 0 && self.columns.first().is_some_and(|c| c.filter.is_empty()) {
            self.filter.update(cx, |f, cx| f.set_text("", cx));
        }
        self.restore.clear();
        self.goto = route.keys.into();
        self.big = false;
        self.focus_preview = false;
        self.select_now(0, row, Some(ScrollStrategy::Center), cx);
    }

    /// Tab：补全成选着的（没选就是第一个）那一项，文件夹后面加 `\`。
    pub(super) fn on_complete_address(&mut self, _: &CompleteAddress, window: &mut Window, cx: &mut Context<Self>) {
        let a = &self.address;
        if !a.editing || !a.input.focus_handle(cx).is_focused(window) {
            cx.propagate();
            return;
        }
        let Some(s) = a.suggestions.get(a.pick.unwrap_or(0)) else { return };
        let text = format!("{}{}{}", a.base, s.name, if s.dir { "\\" } else { "" });
        self.address.input.update(cx, |i, cx| i.set_text(text.clone(), cx));
        self.address_changed(text, true, cx);
    }

    /// ↑↓：在补全里选，输入框跟着变成那一项（和资源管理器一样）。返回是不是地址栏在用这次按键。
    pub(super) fn address_step(&mut self, delta: isize, window: &Window, cx: &mut Context<Self>) -> bool {
        let a = &mut self.address;
        if !a.editing || !a.input.focus_handle(cx).is_focused(window) {
            return false;
        }
        let n = a.suggestions.len();
        if n == 0 {
            return true;
        }
        let cur = a.pick.map_or(if delta > 0 { -1 } else { 0 }, |p| isize::try_from(p).unwrap_or(0));
        let next = (cur + delta).rem_euclid(isize::try_from(n).unwrap_or(1));
        let k = usize::try_from(next).unwrap_or(0);
        a.pick = Some(k);
        a.scroll.scroll_to_item(k);
        if let Some(s) = a.suggestions.get(k) {
            let text = format!("{}{}", a.base, s.name);
            a.input.update(cx, |i, cx| i.set_text(text.clone(), cx));
            self.address_changed(text, false, cx);
        }
        true
    }

    pub(super) fn on_edit_address(&mut self, _: &EditAddress, window: &mut Window, cx: &mut Context<Self>) {
        self.start_address(window, cx);
    }

    pub(super) fn on_toggle_props(&mut self, _: &ToggleProps, _: &mut Window, cx: &mut Context<Self>) {
        self.toggle_props(cx);
    }

    /// 预览的属性区收起 / 展开（所有文件共用，记在设置里）。
    pub fn toggle_props(&mut self, cx: &mut Context<Self>) {
        self.settings.props_folded = !self.settings.props_folded;
        self.save_settings();
        cx.notify();
    }

    /// 转过去以后把键盘焦点还给浏览器（渲染时调）。
    pub(super) fn take_refocus(&mut self, window: &mut Window) {
        if std::mem::take(&mut self.address.refocus) {
            window.focus(&self.focus);
        }
    }

    /// 地址栏：显示着的时候是位置（中间省略，悬停看全路径），点一下变输入框；输入时下面是补全、走路的进度、找不到的原因。
    fn address_el(&self, cols: usize, cx: &mut Context<Self>) -> AnyElement {
        let a = &self.address;
        if !a.editing {
            let full = self.current_address();
            let empty = full.is_empty();
            let shown = if empty { tr!("输入路径（Ctrl+L）", "Type a path (Ctrl+L)").to_owned() } else { bar::short_path(&full, cols) };
            let tip_text = if empty { tr!("单击输入路径", "Click to type a path").to_owned() } else { full };
            return div()
                .id("address")
                .flex_1()
                .min_w_0()
                .h(px(24.))
                .px(px(6.))
                .flex()
                .items_center()
                .rounded(px(5.))
                .overflow_hidden()
                .whitespace_nowrap()
                .cursor(CursorStyle::IBeam)
                .hover(|s| s.bg(rgba(hover())))
                .text_size(px(12.))
                .text_color(rgb(if empty { tertiary() } else { secondary() }))
                .child(shown)
                .tooltip(move |_, cx| tip(tip_text.clone(), cx))
                .on_click(cx.listener(|this, _, window, cx| this.start_address(window, cx)))
                .into_any_element();
        }
        let mut drop = div().flex().flex_col().p(px(4.)).gap(px(1.)).text_size(px(12.));
        let mut any = false;
        if let Some(t) = &a.busy {
            let p = t.snapshot();
            let text =
                if p.reported() { trf!("正在查找… {}", "Looking it up… {}", p.text()) } else { tr!("正在查找…", "Looking it up…").to_owned() };
            drop = drop.child(div().px(px(6.)).py(px(3.)).text_color(rgb(secondary())).child(text));
            any = true;
        }
        if let Some(e) = &a.error {
            drop = drop.child(div().px(px(6.)).py(px(3.)).text_color(rgb(danger())).child(e.clone()));
            any = true;
        }
        if a.busy.is_none() && !a.suggestions.is_empty() {
            let mut list = crate::scrollbar::area_with("address-suggest", &a.scroll).flex().flex_col().max_h(px(300.)).pr(px(crate::scrollbar::GUTTER));
            for (i, s) in a.suggestions.iter().enumerate() {
                let text = format!("{}{}{}", a.base, s.name, if s.dir { "\\" } else { "" });
                let picked = a.pick == Some(i);
                list = list.child(
                    div()
                        .id(("suggest", i))
                        .flex_none()
                        .h(px(22.))
                        .px(px(6.))
                        .flex()
                        .items_center()
                        .gap_2()
                        .rounded(px(4.))
                        .cursor_pointer()
                        .whitespace_nowrap()
                        .overflow_hidden()
                        .when(picked, |d| d.bg(rgb(theme::selected())).text_color(rgb(on_accent())))
                        .when(!picked, |d| d.hover(|d| d.bg(rgba(hover()))))
                        .child(div().flex_none().text_color(rgb(if picked { on_accent_muted() } else { tertiary() })).child(if s.dir { "▸" } else { " " }))
                        .child(div().flex_1().min_w_0().text_ellipsis().child(s.name.clone()))
                        // 按下就补全并保持输入框聚焦（不让失焦恢复地址栏）。
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, window, cx| {
                                window.prevent_default();
                                cx.stop_propagation();
                                this.address.input.update(cx, |i, cx| i.set_text(text.clone(), cx));
                                this.address_changed(text.clone(), true, cx);
                                window.focus(&this.address.input.focus_handle(cx));
                            }),
                        ),
                );
            }
            drop = drop.child(list);
            any = true;
        }
        let mut el = div().id("address-edit").relative().flex_1().min_w_0().child(a.input.clone());
        if any {
            el = el.child(
                deferred(
                    div()
                        .absolute()
                        .top(px(28.))
                        .left_0()
                        .right_0()
                        .min_w(px(320.))
                        .bg(rgb(panel()))
                        .border_1()
                        .border_color(rgb(border()))
                        .rounded(px(6.))
                        .shadow_lg()
                        .occlude()
                        .on_mouse_down(MouseButton::Left, |_, window, cx| {
                            window.prevent_default();
                            cx.stop_propagation();
                        })
                        .child(drop),
                )
                .with_priority(Z_ADDRESS),
            );
        }
        el.into_any_element()
    }

    /// 全局任务进度：阶段 + 百分比、小进度条；悬停写任务名和整句，点一下展开控制台。
    fn progress_el(&self, cols: usize, cx: &mut Context<Self>) -> Option<AnyElement> {
        let (title, p, started, n) = self.global_progress()?;
        let full = format!("{title}\n{}\n{}", p.text(), tr!("单击展开控制台", "Click to open the console"));
        let label = progress_label(&p, n);
        let shown = vnab_core::text::truncate(&label, cols);
        Some(
            div()
                .id("global-progress")
                .flex_none()
                .h(px(26.))
                .px(px(8.))
                .flex()
                .items_center()
                .gap_2()
                .rounded(px(6.))
                .cursor_pointer()
                .hover(|s| s.bg(rgba(hover())))
                .whitespace_nowrap()
                .text_size(px(12.))
                .text_color(rgb(accent_text()))
                .when(cols > 0, |s| s.child(shown))
                .child(crate::console::progress_bar(p.fraction(), started, 4.).w(px(40.)).flex_none())
                .tooltip(move |_, cx| tip(full.clone(), cx))
                .on_click(cx.listener(|this, _, _, cx| {
                    this.settings.console = true;
                    this.save_settings();
                    cx.notify();
                }))
                .into_any_element(),
        )
    }

    /// 顶栏。
    pub(super) fn toolbar(&mut self, width: f32, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.take_refocus(window);
        let shell = self.game_shell();
        let sep = || div().flex_none().w(px(1.)).h(px(18.)).bg(rgb(border()));
        let (open, file) = (tr!("打开文件夹…", "Open folder…"), tr!("文件…", "File…"));
        let (tools, viewer, port, more) =
            (tr!("工具 ▾", "Tools ▾"), tr!("立绘查看器", "Character viewer"), tr!("导出移植数据包", "Export port package"), tr!("更多 ▾", "More ▾"));
        let (export, search, console, vfs, settings) =
            (tr!("导出…", "Export…"), tr!("搜索", "Search"), tr!("控制台", "Console"), tr!("虚拟路径", "Virtual paths"), tr!("设置", "Settings"));
        let lang = if vnab_core::i18n::zh() { "EN" } else { "中" };
        let engine_name = shell
            .as_ref()
            .map(|g| match &g.state {
                GameState::Ready(game) => self.game_meta.get(game.root()).and_then(|m| m.badge.clone()).unwrap_or_else(|| g.name.to_owned()),
                _ => g.name.to_owned(),
            })
            .unwrap_or_default();
        let labels = bar::Labels {
            left: &[open, file],
            game_fixed: &[engine_name.as_str(), tools],
            game_extra: &[viewer, port],
            more,
            right: &[export, search, console, vfs, settings, lang],
        };
        let progress = self.global_progress().map(|(_, p, _, n)| progress_label(&p, n));
        let plan = bar::layout(width, &labels, shell.is_some(), progress.as_deref(), self.address.editing);
        let mut row = div()
            .h(px(42.))
            .px(px(10.))
            .flex()
            .items_center()
            .gap_2()
            .bg(rgb(panel()))
            .border_b_1()
            .border_color(rgb(border()))
            .child(
                button("home", "⌂", false, self.columns.len() > 1 || self.preview.is_some())
                    .tooltip(|_, cx| tip(tr!("回到起始位置", "Back to the places"), cx))
                    .on_click(cx.listener(|this, _, _, cx| this.go_to_depth(0, cx))),
            )
            .child(
                button("up", "‹", false, self.active > 0 || self.big)
                    .tooltip(|_, cx| tip(tr!("上一层", "Up one level"), cx))
                    .on_click(cx.listener(|this, _, _, cx| this.back(cx))),
            )
            .child(button("open", open, true, true).on_click(cx.listener(|this, _, _, cx| this.pick(false, cx))))
            .child(button("open-file", file, false, true).on_click(cx.listener(|this, _, _, cx| this.pick(true, cx))));
        let address = self.address_el(plan.path_cols, cx);
        match shell {
            Some(g) => {
                // 读完之前（或打不开时）工具、立绘查看器、导出移植数据包灰着，悬停写为什么。
                let (ready, why) = match &g.state {
                    GameState::Ready(game) => (Some(game.clone()), String::new()),
                    GameState::Loading => (None, tr!("正在读取游戏，完成后可用", "The game is still being read; available once it is done").to_owned()),
                    GameState::Failed(e) => (None, trf!("无法打开这个游戏：{e}", "The game could not be opened: {e}")),
                };
                let engine_tip = match &g.state {
                    GameState::Ready(game) => {
                        self.game_meta.get(game.root()).and_then(|m| m.tip.clone()).unwrap_or_else(|| format!("{}\n{}", g.name, game.engine().description()))
                    }
                    GameState::Loading => trf!("{} · 正在读取…", "{} · Loading…", g.name),
                    GameState::Failed(e) => trf!("{} · 打开失败：{e}", "{} · Failed to open: {e}", g.name),
                };
                let gated = |id: &'static str, label: &'static str, why: &str| {
                    let why = why.to_owned();
                    button(id, label, false, ready.is_some()).when(ready.is_none(), move |b| b.tooltip(move |_, cx| tip(why.clone(), cx)))
                };
                let mut group = div()
                    .flex_1()
                    .min_w_0()
                    .h(px(32.))
                    .px(px(8.))
                    .flex()
                    .items_center()
                    .gap_2()
                    .rounded(px(7.))
                    .border_1()
                    .border_color(rgb(border()))
                    .bg(rgb(background()))
                    .child(
                        div()
                            .id("engine-name")
                            .flex_none()
                            .whitespace_nowrap()
                            .text_size(px(12.))
                            .text_color(rgb(if ready.is_some() { accent_text() } else { tertiary() }))
                            .child(engine_name.clone())
                            .tooltip(move |_, cx| tip(engine_tip.clone(), cx)),
                    )
                    .child(address);
                let anchor_cell = self.tools_anchor.clone();
                let tools_btn = gated("tools", tools, &why).relative().child(canvas(move |b, _, _| anchor_cell.set(b), |_, (), _, _| {}).absolute().inset_0());
                group = if !plan.game_buttons {
                    group
                } else {
                    group.child(if ready.is_some() {
                        tools_btn.on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, ev: &MouseDownEvent, _, cx| {
                                cx.stop_propagation();
                                this.toggle_tools_menu(ev.position, cx);
                            }),
                        )
                    } else {
                        tools_btn
                    })
                };
                if !plan.game_buttons {
                } else if plan.compact {
                    let more_cell = self.game_more_anchor.clone();
                    let b = gated("game-more", more, &why).relative().child(canvas(move |b, _, _| more_cell.set(b), |_, (), _, _| {}).absolute().inset_0());
                    group = group.child(match ready.clone() {
                        Some(g) => b.on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                                cx.stop_propagation();
                                this.open_game_more_menu(g.clone(), ev.position, cx);
                            }),
                        ),
                        None => b,
                    });
                } else {
                    let (v, p) = (gated("viewer", viewer, &why), gated("port", port, &why));
                    group = match ready {
                        Some(_) => group
                            .child(v.on_click(cx.listener(|this, _, _, cx| this.open_viewer(cx))))
                            .child(p.on_click(cx.listener(|this, _, _, cx| this.export_port(cx)))),
                        None => group.child(v).child(p),
                    };
                }
                row = row.child(sep()).child(group).child(sep());
            }
            None => row = row.child(sep()).child(address),
        }
        let export_cell = self.export_anchor.clone();
        row.children(self.progress_el(plan.progress_cols, cx).filter(|_| plan.progress_shown))
            .child(
                button("export", export, false, true)
                    .relative()
                    .child(canvas(move |b, _, _| export_cell.set(b), |_, (), _, _| {}).absolute().inset_0())
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, ev: &MouseDownEvent, _, cx| {
                            cx.stop_propagation();
                            this.open_export_menu(ev.position, cx);
                        }),
                    ),
            )
            .child(
                button("global-find", search, self.global.is_some(), true)
                    .tooltip(|_, cx| tip(tr!("搜索当前游戏的全部资源（Ctrl+F）", "Search every resource of the game (Ctrl+F)"), cx))
                    .on_click(cx.listener(|this, _, w, cx| this.on_global_find(&GlobalFind, w, cx))),
            )
            .child(button("console", console, self.settings.console, true).on_click(cx.listener(|this, _, w, cx| this.on_console(&ToggleConsole, w, cx))))
            .child(sep())
            // 虚拟路径和光暗放在一起：点了都有从按钮扩开的过渡。
            .child(
                button("vfs", vfs, self.settings.virtual_paths, true)
                    .tooltip(|_, cx| {
                        tip(
                            tr!(
                                "开：游戏目录按引擎实际读取的样子列出（合并全部封包、算上 update）；关：照磁盘和封包原样",
                                "On: the game folder as the engine reads it (archives merged, updates applied); off: as on disk and in the archives"
                            ),
                            cx,
                        )
                    })
                    .on_click(cx.listener(|this, ev: &ClickEvent, w, cx| this.toggle_virtual_paths(ev.position(), w, cx))),
            )
            .child(
                // 和 GalTranslPP（ElaAppBar）一样：亮色时是月亮和星星，暗色时是太阳。
                theme::icon_button("theme", if theme::is_dark() { theme::ICON_SUN } else { theme::ICON_MOON })
                    .tooltip(|_, cx| tip(if theme::is_dark() { tr!("换成亮色", "Switch to light") } else { tr!("换成暗色", "Switch to dark") }, cx))
                    .on_click(cx.listener(|this, ev: &ClickEvent, w, cx| this.toggle_theme(ev.position(), w, cx))),
            )
            .child(sep())
            .child(button("settings", settings, false, true).on_click(cx.listener(|this, _, w, cx| this.on_settings(&OpenSettings, w, cx))))
            .child(button("lang", lang, false, true).on_click(cx.listener(|this, _, _, cx| {
                let zh = !vnab_core::i18n::zh();
                this.set_language(zh, cx);
            })))
    }
}

/// 全局任务进度的字：阶段 + 百分比（没报进度的写“运行中…”），几个任务同时跑时后面加“+N”。
fn progress_label(p: &vnab_core::task::Progress, n: usize) -> String {
    let mut s = match p.short() {
        s if !s.is_empty() => s,
        _ if p.reported() => p.text(),
        _ => tr!("运行中…", "Running…").to_owned(),
    };
    if n > 1 {
        s.push_str(&format!(" +{}", n - 1));
    }
    s
}
