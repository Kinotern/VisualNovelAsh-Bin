//! 主窗口右键菜单、顶栏下拉菜单、导出调度与确认框协调器。
//!
//! 菜单数据模型、渲染壳与注册表全部收敛在 [`crate::menu`]；本模块仅负责：
//! - 从 `Browser` 当前状态采样上下文并交由 `crate::menu::registry` 装配 [`MenuModel`]；
//! - 管理后台线程查询（`item_tools` / `export_actions` / `import_actions` / 壳检测）与原地无闪刷新；
//! - 派发统一的 [`BrowserAction`] 到浏览器、预览、编辑器、图层面板、搜索与输入框。

use vnab_core::browse::{ExportAction, ImportAction, Tool};

use crate::menu::{BrowserAction, LayerMenuAction, MenuAnchor, MenuBuilder, MenuGroup, MenuItem, MenuModel, MenuState, RowMenu, registry};

use super::*;

/// 主窗口全局唯一活跃弹层（互斥状态机：任意时刻最多只有一个浮层打开）。
pub enum BrowserPopup {
    Menu {
        state: MenuState<BrowserAction>,
        /// 异步后台取工具匹配编号（`0` = 非异步菜单）。
        req: u64,
        /// 列行 / 顶栏导出菜单的重建上下文。
        row: Option<RowMenu>,
        /// 顶栏 `工具 ▾` 对应的游戏根目录（工具到达后原地刷新）。
        tools_root: Option<PathBuf>,
    },
    Slider {
        field: preview::Field,
        anchor: MenuAnchor,
    },
}

impl Browser {
    /// 打开任意统一菜单模型（自动关闭旧弹层；若模型为空则不弹出空壳框）。
    pub fn open_context_menu(&mut self, id: &'static str, anchor: MenuAnchor, model: MenuModel<BrowserAction>, cx: &mut Context<Self>) {
        self.close_all_popups();
        if let Some(state) = MenuState::new(id, anchor, model) {
            self.popup = Some(BrowserPopup::Menu { state, req: 0, row: None, tools_root: None });
        }
        cx.notify();
    }

    /// 打开或切换动画竖向数值滑块弹层（带全窗非穿透 `PopupScrim`）。
    pub fn toggle_slider_popup(&mut self, field: preview::Field, anchor: MenuAnchor, cx: &mut Context<Self>) {
        let same = matches!(self.popup, Some(BrowserPopup::Slider { field: f, .. }) if f == field);
        self.close_all_popups();
        if !same {
            self.popup = Some(BrowserPopup::Slider { field, anchor });
        }
        cx.notify();
    }

    /// 打开单行输入框右键菜单（剪切 / 复制 / 粘贴 / 全选）。
    pub fn open_text_input_menu(&mut self, input: Entity<TextInput>, pos: Point<Pixels>, cx: &mut Context<Self>) {
        let (has_sel, has_text) = {
            let r = input.read(cx);
            (r.has_selection(), !r.text().is_empty())
        };
        let target = input.clone();
        let model = registry::build_text_input_menu(has_sel, has_text, move |op| BrowserAction::TextInput { input: target.clone(), op });
        self.open_context_menu("input-menu", MenuAnchor::Cursor(pos), model, cx);
    }

    /// 右键点击列表中的一行。宿主的项马上显示，引擎的工具、ABI 11 动作与壳检测在后台线程异步补齐。
    pub fn open_menu(&mut self, depth: usize, row: usize, pos: Point<Pixels>, cx: &mut Context<Self>) {
        let Some(col) = self.columns.get(depth) else { return };
        if self.column_busy(col).is_some() || col.item(row).is_none() {
            return;
        }
        let rows = if col.marks.contains(row) && col.marks.rows.len() > 1 { col.marks.targets(None) } else { vec![row] };
        let items: Vec<Item> = rows.iter().filter_map(|&r| col.item(r).cloned()).collect();
        let spec = RowMenu { depth, rows, items, game: col.game.clone(), export_only: false, column_listed: col.loc.is_some() };
        self.menu_req += 1;
        let req = self.menu_req;
        let places = if depth == 0 && spec.items.len() == 1 {
            spec.items.first().and_then(|i| if let Loc::Path(p) = &i.loc { model::cached_game(p) } else { None })
        } else {
            None
        };
        let game_tools = places.as_ref().map(|g| self.game_tools(g)).unwrap_or_default();
        let (cached_ex, cached_im) = match (spec.items.as_slice(), self.preview.as_ref()) {
            ([item], Some(p)) if p.loc.key() == item.loc.key() => (p.export_actions.clone(), p.import_actions.clone()),
            _ => (Vec::new(), Vec::new()),
        };
        let missing_single = spec.items.len() == 1 && spec.items.first().is_some_and(|i| i.tag.origin.as_ref().is_some_and(|o| o.missing));
        let async_query = depth > 0 && spec.items.len() == 1 && !missing_single;
        let model = if !async_query {
            registry::build_row_menu(&spec, Some(&[]), &[], &[], places.as_ref(), &game_tools, None)
        } else {
            registry::build_row_menu(&spec, None, &cached_ex, &cached_im, places.as_ref(), &game_tools, None)
        };
        if async_query && let [item] = spec.items.as_slice() {
            let exe_path = registry::host_exe_path(item, spec.game.as_ref());
            if spec.game.is_some() || exe_path.is_some() {
                let (tx, item, g) = (self.tx.clone(), item.clone(), spec.game.clone());
                let s = g.as_ref().map(|g| self.settings.engine(g.engine().id()));
                std::thread::spawn(move || {
                    let (tools, export_actions, import_actions) = match (g, s) {
                        (Some(g), Some(s)) => (g.item_tools(&item, &s), g.export_actions(&item, &s), g.import_actions(&item, &s)),
                        _ => (Vec::new(), Vec::new(), Vec::new()),
                    };
                    let packer = exe_path.and_then(|p| match vnab_core::unpack::detect_file(&p) {
                        Ok(Some(info)) => Some((p, info)),
                        Ok(None) => None,
                        Err(err) => {
                            let _ = tx.send(Event::Log(vnab_core::log::Record::Line(vnab_core::log::Line::warn(
                                vnab_core::log::Cat::Check,
                                trf!("加壳检测读取失败（{}）：{err:#}", "Packer check read failed ({}): {err:#}", p.display()),
                            ))));
                            None
                        }
                    });
                    let _ = tx.send(Event::MenuTools { req, tools, export_actions, import_actions, packer });
                });
            }
        }
        self.close_all_popups();
        if let Some(state) = MenuState::new("context-menu", MenuAnchor::Cursor(pos), model) {
            self.popup = Some(BrowserPopup::Menu { state, req, row: Some(spec), tools_root: None });
        }
        cx.notify();
    }

    /// 后台取到的引擎工具、ABI 11 导出 / 导入动作与 exe 壳检测结果。
    pub(super) fn menu_tools(
        &mut self, req: u64, tools: Vec<Tool>, export_actions: Vec<ExportAction>, import_actions: Vec<ImportAction>,
        packer: Option<(PathBuf, vnab_core::unpack::PackerInfo)>,
    ) {
        let Some(BrowserPopup::Menu { state, req: cur_req, row: Some(spec), .. }) = &mut self.popup else { return };
        if *cur_req != req {
            return;
        }
        let mut model = registry::build_row_menu(spec, Some(&tools), &export_actions, &import_actions, None, &[], packer.as_ref());
        if spec.export_only && model.is_empty() {
            model = empty_export_placeholder();
        }
        if model.is_empty() {
            self.popup = None;
        } else {
            state.replace_model(model);
        }
    }

    /// 整游戏工具到达后，若起始位置菜单或顶栏 `工具 ▾` 菜单正指向该游戏目录，立即原地刷新。
    pub(super) fn refresh_game_tool_menus(&mut self, root: &Path, tools: &[Tool]) {
        let Some(BrowserPopup::Menu { state, row, tools_root, .. }) = &mut self.popup else { return };
        if tools_root.as_deref() == Some(root)
            && let Some(g) = model::cached_game(root)
        {
            let model = registry::build_tools_menu(&g, tools, false);
            if model.is_empty() {
                self.popup = None;
            } else {
                state.replace_model(model);
            }
            return;
        }
        if let Some(spec) = row
            && spec.depth == 0
            && spec.items.first().is_some_and(|i| matches!(&i.loc, Loc::Path(p) if p == root))
            && let Some(g) = model::cached_game(root)
        {
            state.replace_model(registry::build_row_menu(spec, None, &[], &[], Some(&g), tools, None));
        }
    }

    /// 左键点击栏头排序按钮（`名称 ↑`）：仅展示排序依据与升序 / 降序。
    pub fn open_sort_menu(&mut self, depth: usize, anchor: MenuAnchor, cx: &mut Context<Self>) {
        let Some(col) = self.columns.get(depth) else { return };
        let model = registry::build_sort_menu(depth, col.sort);
        self.open_context_menu("sort-menu", anchor, model, cx);
    }

    /// 右键点击栏目空白处。
    pub fn open_column_menu(&mut self, depth: usize, anchor: MenuAnchor, cx: &mut Context<Self>) {
        let Some(col) = self.columns.get(depth) else { return };
        let has_files = col.view.iter().any(|&i| col.source().get(i).is_some_and(|it| !model::is_container(it)));
        let model = registry::build_column_menu(depth, col.sort, has_files, col.loc.is_some());
        self.open_context_menu("column-menu", anchor, model, cx);
    }

    /// 顶栏 `工具 ▾` 下拉菜单（并入统一互斥弹层与空壳守卫）。
    pub fn toggle_tools_menu(&mut self, fallback: Point<Pixels>, cx: &mut Context<Self>) {
        let already = matches!(&self.popup, Some(BrowserPopup::Menu { tools_root: Some(_), .. }));
        self.close_all_popups();
        if already {
            cx.notify();
            return;
        }
        let Some(game) = self.current_game() else {
            cx.notify();
            return;
        };
        let loading = !matches!(self.tool_cache.get(game.root()), Some(Some(_)));
        let tools = self.game_tools(&game);
        let model = registry::build_tools_menu(&game, &tools, loading);
        let anchor = MenuAnchor::below_or_cursor(self.tools_anchor.get(), fallback);
        if let Some(state) = MenuState::new("tools-menu", anchor, model) {
            self.popup = Some(BrowserPopup::Menu { state, req: 0, row: None, tools_root: Some(game.root().to_path_buf()) });
        }
        cx.notify();
    }

    /// 顶栏窄窗口 `更多 ▾` 下拉菜单（复用与 `PlacesRow` 相同的查看器 / 移植包配置）。
    pub fn open_game_more_menu(&mut self, game: Arc<dyn Game>, fallback: Point<Pixels>, cx: &mut Context<Self>) {
        let anchor = MenuAnchor::below_or_cursor(self.game_more_anchor.get(), fallback);
        let model = registry::build_game_more_menu(&game);
        self.open_context_menu("game-more-menu", anchor, model, cx);
    }

    /// 顶栏 `导出…` 下拉菜单：与列行右键共享同一装配，带 `column_busy` 守卫、Places 移植包与 PE 壳检测。
    pub fn open_export_menu(&mut self, fallback: Point<Pixels>, cx: &mut Context<Self>) {
        let already = matches!(&self.popup, Some(BrowserPopup::Menu { row: Some(r), .. }) if r.export_only);
        self.close_all_popups();
        if already {
            cx.notify();
            return;
        }
        let d = self.active;
        let Some(col) = self.columns.get(d) else { return };
        if self.column_busy(col).is_some() {
            let mut b = MenuBuilder::new();
            b.push(MenuGroup::Export, MenuItem::new("export.busy", tr!("正在读取当前栏…", "Reading this column…"), BrowserAction::Noop).enabled(false));
            let anchor = MenuAnchor::below_or_cursor(self.export_anchor.get(), fallback);
            self.open_context_menu("export-menu", anchor, b.build(), cx);
            return;
        }
        let rows = col.marks.targets(col.selected);
        let items: Vec<Item> = rows.iter().filter_map(|&r| col.item(r).cloned()).collect();
        let spec = RowMenu { depth: d, rows, items, game: col.game.clone(), export_only: true, column_listed: col.loc.is_some() };
        self.menu_req += 1;
        let req = self.menu_req;
        let places = if d == 0 { spec.items.first().and_then(|i| if let Loc::Path(p) = &i.loc { model::cached_game(p) } else { None }) } else { None };
        let cached_ex = match (spec.items.as_slice(), self.preview.as_ref()) {
            ([item], Some(p)) if p.loc.key() == item.loc.key() => p.export_actions.clone(),
            _ => Vec::new(),
        };
        let missing_single = spec.items.len() == 1 && spec.items.first().is_some_and(|i| i.tag.origin.as_ref().is_some_and(|o| o.missing));
        let exe_path = (d > 0 && spec.items.len() == 1 && !missing_single)
            .then(|| spec.items.first().and_then(|it| registry::host_exe_path(it, spec.game.as_ref())))
            .flatten();
        let async_query = d > 0 && spec.items.len() == 1 && !missing_single && (spec.game.is_some() || exe_path.is_some());
        let mut model = registry::build_row_menu(&spec, if async_query { None } else { Some(&[]) }, &cached_ex, &[], places.as_ref(), &[], None);
        if model.is_empty() {
            model = empty_export_placeholder();
        }
        if async_query && let [item] = spec.items.as_slice() {
            let (tx, item, g) = (self.tx.clone(), item.clone(), spec.game.clone());
            let s = g.as_ref().map(|g| self.settings.engine(g.engine().id()));
            std::thread::spawn(move || {
                let (tools, export_actions) = match (g, s) {
                    (Some(g), Some(s)) => (g.item_tools(&item, &s), g.export_actions(&item, &s)),
                    _ => (Vec::new(), Vec::new()),
                };
                let packer = exe_path.and_then(|p| match vnab_core::unpack::detect_file(&p) {
                    Ok(Some(info)) => Some((p, info)),
                    Ok(None) => None,
                    Err(err) => {
                        let _ = tx.send(Event::Log(vnab_core::log::Record::Line(vnab_core::log::Line::warn(
                            vnab_core::log::Cat::Check,
                            trf!("加壳检测读取失败（{}）：{err:#}", "Packer check read failed ({}): {err:#}", p.display()),
                        ))));
                        None
                    }
                });
                let _ = tx.send(Event::MenuTools { req, tools, export_actions, import_actions: Vec::new(), packer });
            });
        }
        let anchor = MenuAnchor::below_or_cursor(self.export_anchor.get(), fallback);
        if let Some(state) = MenuState::new("export-menu", anchor, model) {
            self.popup = Some(BrowserPopup::Menu { state, req, row: async_query.then_some(spec), tools_root: None });
        }
        cx.notify();
    }

    pub fn open_console_menu(&mut self, pos: Point<Pixels>, cx: &mut Context<Self>) {
        let sel = self.console.sel.filter(|s| !s.is_empty()).map(|_| self.console_text(true));
        let all = if self.console.log.is_empty() { String::new() } else { self.console_text(false) };
        let model = registry::build_console_menu(sel, all);
        self.open_context_menu("console-menu", MenuAnchor::Cursor(pos), model, cx);
    }

    pub fn open_props_menu(&mut self, pos: Point<Pixels>, cx: &mut Context<Self>) {
        let Some(p) = &self.preview else { return };
        let model = registry::build_props_menu(p.props.selected_text(), p.props.all_text(), BrowserAction::CopyText, BrowserAction::SelectAllProps);
        self.open_context_menu("props-menu", MenuAnchor::Cursor(pos), model, cx);
    }

    /// 统一派发主窗口菜单动作。
    pub fn menu_action(&mut self, action: BrowserAction, window: &mut Window, cx: &mut Context<Self>) {
        self.close_all_popups();
        match action {
            BrowserAction::ExportRows { depth, rows, target } => self.export_rows(depth, &rows, target, cx),
            BrowserAction::ExportColumn { depth } => {
                let Some(col) = self.columns.get(depth) else { return };
                let Some(loc) = col.loc.clone() else { return };
                let item = Item { name: col.title.clone(), kind: ItemKind::Dir, size: 0, count: None, time: 0, loc, tag: vnab_core::browse::Tag::default() };
                let game = col.game.clone();
                self.export_folder(vec![item], game, model::ExportTarget::Original, cx);
            }
            BrowserAction::ExportItem(g, loc, act) => self.run_export_action(g, loc, act, cx),
            BrowserAction::ImportItem(g, loc, act) => self.run_import_action(g, loc, act, cx),
            BrowserAction::PreviewOriginal { depth, item } => {
                self.guard(cx, move |this, cx| {
                    let Some(col) = this.columns.get_mut(depth) else { return };
                    let Some(row) = col.row_of_key(&item.loc.key()) else { return };
                    col.selected = Some(row);
                    col.marks.clear();
                    this.set_active(depth, cx);
                    this.drop_columns(depth + 1);
                    this.load_preview(depth, &item, cx);
                    cx.notify();
                });
                return;
            }
            BrowserAction::OpenEmbedded { depth, item } => {
                self.open_embedded_file(depth, None, &item, cx);
                return;
            }
            BrowserAction::UnpackExe { path, packer_name } => {
                self.settings.console = true;
                self.unpack_exe(path, None, packer_name, cx);
            }
            BrowserAction::UnpackExeSaveAs { path, packer_name } => {
                self.settings.console = true;
                self.unpack_exe_save_as(path, packer_name, cx);
            }
            BrowserAction::ArchiveAction { path, embedded, extract } => {
                self.archive_action(path, embedded, extract, false, cx);
            }
            BrowserAction::ExpandStego(path) => {
                self.expand_stego(path, window, cx);
            }
            BrowserAction::CopyText(t) => cx.write_to_clipboard(ClipboardItem::new_string(t)),
            BrowserAction::Reveal(p) => cx.reveal_path(&p),
            BrowserAction::RemoveRoot(p) => {
                self.guard(cx, move |this, cx| {
                    this.settings.roots.retain(|r| *r != p);
                    this.save_settings();
                    this.reset_roots();
                    this.clear_preview(cx);
                    if !p.exists() {
                        let tx = this.tx.clone();
                        std::thread::spawn(move || {
                            if let Err(err) = vnab_core::cache::clear_for_path(&p) {
                                let _ = tx.send(Event::Log(vnab_core::log::Record::Line(vnab_core::log::Line::warn(
                                    vnab_core::log::Cat::Task,
                                    trf!("清理失效路径缓存失败（{}）：{err:#}", "Failed to clear cache for {}: {err:#}", p.display()),
                                ))));
                            }
                        });
                    }
                    cx.notify();
                });
                return;
            }
            BrowserAction::RemoveRoots(paths) => {
                let n = paths.len();
                self.confirm = Some(Confirm {
                    title: tr!("移除选中项", "Remove selected").to_owned(),
                    text: trf!(
                        "从起始位置移除选中的 {n} 个文件夹？磁盘上的文件夹不会被删除。",
                        "Remove {n} selected folders from places? The folders on disk will not be deleted."
                    ),
                    ok: tr!("移除", "Remove").to_owned(),
                    then: ConfirmAction::RemoveRoots(paths),
                });
            }
            BrowserAction::AskRemoveAll => {
                let n = self.settings.roots.len();
                self.confirm = Some(Confirm {
                    title: tr!("全部移除", "Remove all").to_owned(),
                    text: trf!(
                        "从起始位置里移除全部 {n} 个文件夹？文件夹本身不会被删除。",
                        "Remove all {n} folders from the places? The folders themselves are not deleted."
                    ),
                    ok: tr!("全部移除", "Remove all").to_owned(),
                    then: ConfirmAction::RemoveAllRoots,
                });
            }
            BrowserAction::Tool(g, t) => self.run_tool(&g, &t, cx),
            BrowserAction::Viewer(g) => self.open_viewer_for(g, cx),
            BrowserAction::Port(g) => self.export_port_of(g, cx),
            BrowserAction::SelectAllColumn(d) => self.select_all(d),
            BrowserAction::SelectAllConsole => crate::console::select_all(self),
            BrowserAction::SelectAllProps => {
                if let Some(p) = &self.preview {
                    p.props.select_all();
                    self.copy_target = CopyTarget::Props;
                }
            }
            BrowserAction::SetSort(d, sort) => self.set_sort(d, sort),
            BrowserAction::Refresh => self.refresh(cx),
            BrowserAction::PreviewCopy => {
                if let Some(t) = self.preview.as_ref().and_then(|p| preview::selection_text(p, self.mode)) {
                    cx.write_to_clipboard(ClipboardItem::new_string(t));
                }
            }
            BrowserAction::PreviewSelectAll => preview::text_select_all(self),
            BrowserAction::PreviewToggleNode(i) => preview::text_toggle_node(self, i),
            BrowserAction::PreviewExpandAll => preview::text_expand_all(self, true),
            BrowserAction::PreviewCollapseAll => preview::text_expand_all(self, false),
            BrowserAction::PreviewJsonPretty(on) => preview::text_set_json(self, on, cx),
            BrowserAction::PreviewExport(kind) => preview::ask_and_export(self, kind, cx),
            BrowserAction::PreviewVideoScore(s) => {
                if let Some(v) = self.preview.as_mut().and_then(|p| p.video.as_mut()) {
                    v.choose(s);
                }
            }
            BrowserAction::PreviewVideoTrack(track) => {
                if let Some(v) = self.preview.as_mut().and_then(|p| p.video.as_mut()) {
                    v.switch_audio_track(track);
                }
            }
            BrowserAction::PreviewSetMode(mode) => {
                self.mode = mode;
                if let Some(p) = &mut self.preview {
                    p.sel = None;
                    p.scroll = UniformListScrollHandle::new();
                }
            }
            BrowserAction::EditorCut => self.with_editor(window, cx, |e, cx| e.cut_to_clipboard(cx)),
            BrowserAction::EditorCopy => self.with_editor(window, cx, |e, cx| e.copy_to_clipboard(cx)),
            BrowserAction::EditorPaste => self.with_editor(window, cx, |e, cx| e.paste_from_clipboard(cx)),
            BrowserAction::EditorSelectAll => self.with_editor(window, cx, |e, cx| e.select_all_text(cx)),
            BrowserAction::EditorUndo => self.with_editor(window, cx, |e, cx| e.undo_edit(cx)),
            BrowserAction::EditorRedo => self.with_editor(window, cx, |e, cx| e.redo_edit(cx)),
            BrowserAction::Layer(act) => self.dispatch_layer_menu(act, cx),
            BrowserAction::StudioExpandAll => preview::studio::set_all_sections_collapsed(self, false),
            BrowserAction::StudioCollapseAll => preview::studio::set_all_sections_collapsed(self, true),
            BrowserAction::SearchJump { chain, key, at } => self.jump_to(&chain, key, at, cx),
            BrowserAction::SearchExpandAll => {
                if let Some(g) = &mut self.global {
                    g.expand_all();
                }
            }
            BrowserAction::SearchCollapseAll => {
                if let Some(g) = &mut self.global {
                    g.collapse_all();
                }
            }
            BrowserAction::TextInput { input, op } => {
                input.update(cx, |e, cx| e.apply_menu_op(op, window, cx));
                window.focus(&input.read(cx).focus_handle(cx));
            }
            BrowserAction::Noop => {}
        }
        cx.notify();
    }

    fn with_editor(
        &mut self, window: &mut Window, cx: &mut Context<Self>, f: impl FnOnce(&mut preview::editor::CodeEditor, &mut Context<preview::editor::CodeEditor>),
    ) {
        if let Some(ed) = self.preview.as_ref().and_then(|p| p.editor.clone()) {
            ed.update(cx, f);
            window.focus(&ed.read(cx).focus_handle(cx));
        }
    }

    fn dispatch_layer_menu(&mut self, act: LayerMenuAction, cx: &mut Context<Self>) {
        match act {
            LayerMenuAction::CopyName(name) => cx.write_to_clipboard(ClipboardItem::new_string(name)),
            other => preview::layers::dispatch_menu_action(self, other, cx),
        }
    }

    /// 确认框的回答。
    pub fn resolve_confirm(&mut self, ok: bool, cx: &mut Context<Self>) {
        let Some(c) = self.confirm.take() else { return };
        if ok {
            match c.then {
                ConfirmAction::RemoveRoots(paths) => {
                    self.guard(cx, move |this, cx| {
                        let removed: HashSet<PathBuf> = paths.into_iter().collect();
                        let missing: Vec<PathBuf> = removed.iter().filter(|p| !p.exists()).cloned().collect();
                        this.settings.roots.retain(|p| !removed.contains(p));
                        this.save_settings();
                        this.reset_roots();
                        this.clear_preview(cx);
                        if !missing.is_empty() {
                            let tx = this.tx.clone();
                            std::thread::spawn(move || {
                                for p in missing {
                                    if let Err(err) = vnab_core::cache::clear_for_path(&p) {
                                        let _ = tx.send(Event::Log(vnab_core::log::Record::Line(vnab_core::log::Line::warn(
                                            vnab_core::log::Cat::Task,
                                            trf!("清理失效路径缓存失败（{}）：{err:#}", "Failed to clear cache for {}: {err:#}", p.display()),
                                        ))));
                                    }
                                }
                            });
                        }
                        cx.notify();
                    });
                    return;
                }
                ConfirmAction::RemoveAllRoots => {
                    self.guard(cx, |this, cx| {
                        let missing: Vec<PathBuf> = this.settings.roots.iter().filter(|r| !r.exists()).cloned().collect();
                        this.settings.roots.clear();
                        this.save_settings();
                        this.reset_roots();
                        this.clear_preview(cx);
                        if !missing.is_empty() {
                            let tx = this.tx.clone();
                            std::thread::spawn(move || {
                                for p in missing {
                                    if let Err(err) = vnab_core::cache::clear_for_path(&p) {
                                        let _ = tx.send(Event::Log(vnab_core::log::Record::Line(vnab_core::log::Line::warn(
                                            vnab_core::log::Cat::Task,
                                            trf!("清理失效路径缓存失败（{}）：{err:#}", "Failed to clear cache for {}: {err:#}", p.display()),
                                        ))));
                                    }
                                }
                            });
                        }
                        cx.notify();
                    });
                    return;
                }
                ConfirmAction::ImportNoPath { game, loc, act } => {
                    self.exec_import_item(game, loc, act, None, cx);
                }
            }
        }
        cx.notify();
    }

    pub(super) fn select_all(&mut self, d: usize) {
        let Some(col) = self.columns.get_mut(d) else { return };
        let files: Vec<usize> = (0..col.view.len()).filter(|&r| d == 0 || col.item(r).is_some_and(|i| !model::is_container(i))).collect();
        col.marks.rows = files.into_iter().collect();
        col.marks.anchor = col.selected;
    }

    pub(super) fn set_sort(&mut self, d: usize, sort: Sort) {
        let Some(col) = self.columns.get_mut(d) else { return };
        col.sort = sort;
        col.resort();
        if let Some(loc) = &col.loc {
            let key = loc.key();
            self.settings.set_sort(&key, sort);
            self.save_settings();
        }
    }

    /// `F5`：重新打开游戏、刷新目录列表并重解当前预览（先检查未保存修改）。
    pub(super) fn refresh(&mut self, cx: &mut Context<Self>) {
        self.guard(cx, |this, cx| {
            this.reload_all(true, cx);
            cx.notify();
        });
    }

    pub(super) fn export_rows(&mut self, depth: usize, rows: &[usize], target: model::ExportTarget, cx: &mut Context<Self>) {
        let Some(col) = self.columns.get(depth) else { return };
        let items: Vec<Item> = rows.iter().filter_map(|&r| col.item(r).cloned()).collect();
        let game = col.game.clone();
        match items.as_slice() {
            [one] if !model::is_container(one) => self.save_as(one.clone(), game, target, cx),
            [] => {}
            _ => self.export_folder(items, game, target, cx),
        }
    }

    pub(super) fn export_folder(&mut self, items: Vec<Item>, game: Option<Arc<dyn Game>>, target: model::ExportTarget, cx: &mut Context<Self>) {
        self.ask_folder(cx, move |this, dir, cx| {
            let settings = this.settings.clone();
            let name =
                if items.len() == 1 { items.first().map(|i| i.name.clone()).unwrap_or_default() } else { vnab_core::log::items(items.len(), "项", "items") };
            let title = trf!("导出 {} → {}", "Export {} → {}", name, dir.display());
            this.spawn_task(title, cx, move |task| model::export_tree(items, game, &settings, &dir, target, task).map(|_| ()));
        });
    }

    fn expand_stego(&mut self, path: PathBuf, window: &Window, cx: &mut Context<Self>) {
        let probe_path = path.clone();
        let probe = cx.background_executor().spawn(async move { vnab_archive::stego::single_archive(&probe_path, &Task::silent()) });
        let preview_req = self.preview_req;
        cx.spawn_in(window, async move |weak, cx| {
            let result = probe.await;
            let _ = cx.update(|window, app| {
                let _ = weak.update(app, |this, cx| {
                    // Don't jump back to a file or open a dialog after the user has navigated away.
                    if this.preview_req != preview_req || this.has_modal() {
                        return;
                    }
                    match result {
                        Ok(Some(entry)) => preview::start_unpack(this, path, entry, window, cx),
                        Ok(None) => this.archive_action(path, true, true, true, cx),
                        Err(e) => {
                            this.settings.console = true;
                            this.put(Line::error(Cat::Task, trf!("无法检查内嵌文件：{e:#}", "Could not check embedded files: {e:#}")));
                        }
                    }
                    cx.notify();
                });
            });
        })
        .detach();
    }

    fn archive_action(&mut self, path: PathBuf, embedded: bool, extract: bool, unpack: bool, cx: &mut Context<Self>) {
        self.settings.console = true;
        if !extract {
            let title = trf!("列出 {}", "List {}", path.display());
            self.spawn_task(title, cx, move |task| {
                let lines: Vec<_> = if embedded {
                    vnab_archive::stego::list_task(&path, task)?.into_iter().map(|e| format!("{} · {} B", e.name, e.size)).collect()
                } else {
                    vnab_archive::archives::list_task(&path, task)?
                        .into_iter()
                        .map(|e| {
                            if e.is_link_or_special() {
                                trf!("{} · 链接或特殊文件", "{} · link or special file", e.path.escape_debug())
                            } else if e.is_password_protected() {
                                trf!("{} · 需要密码", "{} · password protected", e.path.escape_debug())
                            } else if e.is_dir {
                                format!("{}/", e.path.trim_end_matches('/').escape_debug())
                            } else {
                                format!("{} · {} B", e.path.escape_debug(), e.size)
                            }
                        })
                        .collect()
                };
                if lines.is_empty() {
                    task.ok(Cat::List, tr!("没有可列出的成员。", "No members to list."));
                } else {
                    let n = lines.len();
                    task.put(Group::new(Line::ok(Cat::List, trf!("{n} 个成员", "{n} members"))).open().list(&lines));
                }
                Ok(())
            });
            return;
        }
        self.ask_folder(cx, move |this, dir, cx| {
            let name = path.file_name().unwrap_or_else(|| std::ffi::OsStr::new("archive"));
            let filename = if embedded {
                let mut filename = name.to_os_string();
                filename.push(if unpack { ".payload-files" } else { ".payloads" });
                filename
            } else {
                vnab_archive::archives::extraction_folder_name(&name.to_string_lossy()).into()
            };
            let out = dir.join(filename);
            let title = trf!("提取到 {}", "Extract to {}", out.display());
            let refresh = out.clone();
            let _ = this.spawn_task_opts(title, true, Some(refresh), cx, move |task| {
                let count = if unpack {
                    vnab_archive::stego::extract_contents(&path, &out, task)?
                } else if embedded {
                    vnab_archive::stego::extract(&path, &out, task)?
                } else {
                    vnab_archive::archives::extract(&path, &out, task)?
                };
                task.ok(Cat::Export, trf!("已提取 {count} 个文件 → {}", "Extracted {count} files → {}", out.display()));
                Ok(())
            });
        });
    }

    /// 后台静态脱壳到指定目标路径（`dst == None` 时默认写到同目录 `<原名>.crack.exe`，不覆盖已有文件）。
    /// 脱壳完成后自动刷新目录、重解析新产物与宿主 PE 的内嵌文件并重载当前预览。
    pub fn unpack_exe(&mut self, path: PathBuf, dst: Option<PathBuf>, packer_name: String, cx: &mut Context<Self>) {
        let out = dst.clone().unwrap_or_else(|| vnab_core::unpack::default_output_path(&path));
        let out_name = out.file_name().map_or_else(|| out.display().to_string(), |s| s.to_string_lossy().into_owned());
        let title = trf!("解开 {packer_name} 壳 → {out_name}", "Unpack {packer_name} → {out_name}");
        let _ = self.spawn_task_opts(title, true, Some(out), cx, move |task| vnab_core::unpack::unpack_file(&path, dst.as_deref(), task).map(|_| ()));
    }

    /// 弹出系统保存对话框选择路径后，后台静态脱壳（不覆盖已有文件）。
    pub fn unpack_exe_save_as(&mut self, path: PathBuf, packer_name: String, cx: &mut Context<Self>) {
        let default_out = vnab_core::unpack::default_output_path(&path);
        let default_name = default_out.file_name().map_or_else(|| "unpacked.crack.exe".to_owned(), |s| s.to_string_lossy().into_owned());
        let start_dir = path.parent().map(Path::to_path_buf).or_else(|| self.export_dir.clone()).unwrap_or_else(std::env::temp_dir);
        let rx = cx.prompt_for_new_path(&existing_dir(&start_dir), Some(&default_name));
        cx.spawn(async move |weak, cx| {
            if let Ok(Ok(Some(dst))) = rx.await {
                let _ = weak.update(cx, |this, cx| {
                    this.export_dir = dst.parent().map(Path::to_path_buf);
                    this.unpack_exe(path.clone(), Some(dst), packer_name.clone(), cx);
                });
            }
        })
        .detach();
    }

    /// 单文件另存为对话框导出。
    pub(super) fn save_as(&mut self, item: Item, game: Option<Arc<dyn Game>>, target: model::ExportTarget, cx: &mut Context<Self>) {
        let raw = if target.is_original() { item.loc.raw_name() } else { item.loc.file_name() };
        let file = crate::preview::sanitize_file_name(&raw);
        let ext = target.extension_for(item.tag.media);
        let name = match (ext, file.rsplit_once('.')) {
            ("", _) => file.clone(),
            (e, Some((stem, _))) => format!("{stem}.{e}"),
            (e, None) => format!("{file}.{e}"),
        };
        let start = self.export_dir.clone().or_else(|| game.as_ref().map(|g| g.work())).unwrap_or_else(std::env::temp_dir);
        let rx = cx.prompt_for_new_path(&existing_dir(&start), Some(&name));
        cx.spawn(async move |weak, cx| {
            if let Ok(Ok(Some(path))) = rx.await {
                let _ = weak.update(cx, |this, cx| {
                    this.export_dir = path.parent().map(Path::to_path_buf);
                    let settings = this.settings.clone();
                    let title = trf!("导出 {} → {}", "Export {} → {}", item.name, path.display());
                    this.spawn_task(title, cx, move |task| model::export_one(&item, game.as_ref(), &settings, &path, target, task).map(|_| ()));
                });
            }
        })
        .detach();
    }

    /// 顶栏“工具 ▾”和起始位置菜单用的整游戏工具：后台取一次，缓存到刷新、改设置、换语言。
    pub fn game_tools(&mut self, game: &Arc<dyn Game>) -> Vec<Tool> {
        let root = game.root().to_path_buf();
        if let Some(t) = self.tool_cache.get(&root) {
            return t.clone().unwrap_or_default();
        }
        self.tool_cache.insert(root.clone(), None);
        let (tx, g, s) = (self.tx.clone(), game.clone(), self.settings.engine(game.engine().id()));
        std::thread::spawn(move || {
            let tools = g.tools(&s);
            let _ = tx.send(Event::GameTools { root, tools });
        });
        Vec::new()
    }
}

fn empty_export_placeholder() -> MenuModel<BrowserAction> {
    let mut b = MenuBuilder::new();
    b.push(MenuGroup::Export, MenuItem::new("export.empty", tr!("先选择文件", "Select a file first"), BrowserAction::Noop).enabled(false));
    b.build()
}

/// 要先问一句的动作。
pub enum ConfirmAction {
    RemoveAllRoots,
    RemoveRoots(Vec<PathBuf>),
    ImportNoPath { game: Arc<dyn Game>, loc: Loc, act: ImportAction },
}

/// 确认框。
pub struct Confirm {
    pub title: String,
    pub text: String,
    pub ok: String,
    pub then: ConfirmAction,
}
