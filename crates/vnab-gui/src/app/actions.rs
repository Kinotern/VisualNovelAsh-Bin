//! 主浏览窗口键盘快捷键处理。

use super::*;

impl Browser {
    /// 当前是否存在打开的模态对话框（设置、确认框、未保存提示）。
    pub(super) fn has_modal(&self) -> bool {
        self.pending.is_some() || self.confirm.is_some() || self.show_settings
    }

    /// 当前是否存在打开的浮层菜单或滑块弹窗。
    pub(crate) fn has_popups(&self) -> bool {
        self.popup.is_some()
    }

    /// 关闭浏览器与预览区所有浮层菜单与滑块弹窗。
    pub(crate) fn close_all_popups(&mut self) {
        if let Some(menu::BrowserPopup::Slider { field: preview::Field::Fps, .. }) = self.popup {
            self.save_settings();
        }
        self.popup = None;
    }

    /// 窗口根部捕获阶段按键分发：菜单或滑块打开时，最高优先级拦截 `Esc` 与 `↑/↓/Home/End/Enter/Space`，
    /// 确保先于 `CodeEditor` / `TextInput` 生效且绝不穿透驱动底层栏目或预览。
    pub(super) fn on_capture_key_down(&mut self, ev: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        match &mut self.popup {
            Some(menu::BrowserPopup::Menu { state, .. }) => match crate::menu::handle_menu_key(state, ev) {
                crate::menu::MenuKeyOutcome::Ignored => {}
                crate::menu::MenuKeyOutcome::Consumed => {
                    cx.stop_propagation();
                    window.prevent_default();
                    cx.notify();
                }
                crate::menu::MenuKeyOutcome::Dismiss => {
                    cx.stop_propagation();
                    window.prevent_default();
                    self.close_all_popups();
                    cx.notify();
                }
                crate::menu::MenuKeyOutcome::Activate(act) => {
                    cx.stop_propagation();
                    window.prevent_default();
                    self.menu_action(act, window, cx);
                }
            },
            Some(menu::BrowserPopup::Slider { .. }) if ev.keystroke.key.as_str() == "escape" => {
                cx.stop_propagation();
                window.prevent_default();
                self.close_all_popups();
                cx.notify();
            }
            _ => {}
        }
    }

    /// 判断键盘焦点是否位于文本输入框（筛选、搜索、命令行、代码编辑器等），此时按键应交由输入框处理。
    pub(super) fn typing(&self, window: &Window) -> bool {
        let on_browser = self.focus.is_focused(window);
        let on_preview = self.preview.as_ref().is_some_and(|p| p.focus.is_focused(window) || p.layers.as_ref().is_some_and(|l| l.focus.is_focused(window)));
        !(on_browser || on_preview)
    }

    fn on_layers_focus(&self, window: &Window) -> bool {
        self.preview.as_ref().and_then(|p| p.layers.as_ref()).is_some_and(|l| l.focus.is_focused(window))
    }

    pub(super) fn on_up(&mut self, _: &MoveUp, window: &mut Window, cx: &mut Context<Self>) {
        if self.has_popups() {
            return;
        }
        if self.address_step(-1, window, cx) {
            return;
        }
        if self.cmd.focus_handle(cx).is_focused(window) {
            self.history_step(-1, cx);
            return;
        }
        if self
            .preview
            .as_ref()
            .and_then(|p| p.hex_edit.as_ref())
            .and_then(|h| h.row_edit.as_ref())
            .is_some_and(|(_, e, _)| e.focus_handle(cx).is_focused(window))
        {
            preview::step_hex_edit(self, -1, window, cx);
            return;
        }
        if self.has_modal() || self.typing(window) {
            return;
        }
        if self.on_layers_focus(window) {
            preview::layers::step_selected(self, -1, cx);
            return;
        }
        self.step(-1, cx);
    }

    pub(super) fn on_down(&mut self, _: &MoveDown, window: &mut Window, cx: &mut Context<Self>) {
        if self.has_popups() {
            return;
        }
        if self.address_step(1, window, cx) {
            return;
        }
        if self.cmd.focus_handle(cx).is_focused(window) {
            self.history_step(1, cx);
            return;
        }
        if self
            .preview
            .as_ref()
            .and_then(|p| p.hex_edit.as_ref())
            .and_then(|h| h.row_edit.as_ref())
            .is_some_and(|(_, e, _)| e.focus_handle(cx).is_focused(window))
        {
            preview::step_hex_edit(self, 1, window, cx);
            return;
        }
        if self.has_modal() || self.typing(window) {
            return;
        }
        if self.on_layers_focus(window) {
            preview::layers::step_selected(self, 1, cx);
            return;
        }
        self.step(1, cx);
    }

    pub(super) fn on_select_up(&mut self, _: &SelectUp, window: &mut Window, cx: &mut Context<Self>) {
        if self.has_modal() || self.has_popups() || self.typing(window) {
            return;
        }
        self.extend_step(-1, cx);
    }

    pub(super) fn on_select_down(&mut self, _: &SelectDown, window: &mut Window, cx: &mut Context<Self>) {
        if self.has_modal() || self.has_popups() || self.typing(window) {
            return;
        }
        self.extend_step(1, cx);
    }

    pub(super) fn on_home(&mut self, _: &MoveHome, window: &mut Window, cx: &mut Context<Self>) {
        if self.has_modal() || self.has_popups() || self.typing(window) {
            cx.propagate();
            return;
        }
        self.jump_edge(false, cx);
    }

    pub(super) fn on_end(&mut self, _: &MoveEnd, window: &mut Window, cx: &mut Context<Self>) {
        if self.has_modal() || self.has_popups() || self.typing(window) {
            cx.propagate();
            return;
        }
        self.jump_edge(true, cx);
    }

    pub(super) fn on_page_up(&mut self, _: &PageUp, window: &mut Window, cx: &mut Context<Self>) {
        if self.has_modal() || self.has_popups() || self.typing(window) {
            return;
        }
        self.step(-15, cx);
    }

    pub(super) fn on_page_down(&mut self, _: &PageDown, window: &mut Window, cx: &mut Context<Self>) {
        if self.has_modal() || self.has_popups() || self.typing(window) {
            return;
        }
        self.step(15, cx);
    }

    /// `→`：选中容器时进入子栏；选中普通文件时不误触发全宽预览。
    pub(super) fn on_right(&mut self, _: &MoveRight, window: &mut Window, cx: &mut Context<Self>) {
        if self.has_modal() || self.has_popups() || self.typing(window) {
            cx.propagate();
            return;
        }
        let d = self.active;
        let Some(item) = self.columns.get(d).and_then(Column::selected_item).cloned() else { return };
        if model::is_container(&item) {
            let next = d + 1;
            if self.columns.get(next).is_some_and(|c| !c.view.is_empty()) {
                self.select_with_scroll(next, 0, Some(ScrollStrategy::Top), cx);
            }
        } else if model::is_openable_file(&item) {
            let next = d + 1;
            if self.columns.get(next).is_some_and(|c| c.loc.as_ref().is_some_and(|l| l.key() == item.loc.key())) {
                if self.columns.get(next).is_some_and(|c| !c.view.is_empty()) {
                    self.select_with_scroll(next, 0, Some(ScrollStrategy::Top), cx);
                }
            } else {
                self.open_embedded_file(d, None, &item, cx);
            }
        }
    }

    /// `Enter`：确认当前模态框，否则进入容器子栏或切换文件全宽预览。
    pub(super) fn on_enter(&mut self, _: &Enter, window: &mut Window, cx: &mut Context<Self>) {
        if self.has_popups() {
            return;
        }
        if self.confirm.is_some() {
            self.resolve_confirm(true, cx);
            return;
        }
        if self.pending.is_some() {
            self.resolve_pending(Some(true), cx);
            return;
        }
        if self.show_settings || self.typing(window) {
            cx.propagate();
            return;
        }
        let d = self.active;
        let Some(item) = self.columns.get(d).and_then(Column::selected_item).cloned() else { return };
        if model::is_container(&item) {
            let next = d + 1;
            if self.columns.get(next).is_some_and(|c| !c.view.is_empty()) {
                self.select_with_scroll(next, 0, Some(ScrollStrategy::Top), cx);
            }
        } else if model::is_openable_file(&item) {
            self.open_embedded_file(d, None, &item, cx);
        } else {
            // 回车：进出全幅预览（和双击一样）。
            self.big = !self.big;
            cx.notify();
        }
    }

    pub(super) fn on_back(&mut self, _: &Back, window: &mut Window, cx: &mut Context<Self>) {
        if self.has_modal() || self.has_popups() || self.typing(window) {
            cx.propagate();
            return;
        }
        self.back(cx);
    }

    pub(super) fn on_copy(&mut self, _: &CopySelection, _: &mut Window, cx: &mut Context<Self>) {
        if self.copy_target == CopyTarget::Console && self.console.sel.is_some_and(|s| !s.is_empty()) {
            cx.write_to_clipboard(ClipboardItem::new_string(self.console_text(true)));
        } else if self.copy_target == CopyTarget::Props
            && let Some(text) = self.preview.as_ref().and_then(|p| p.props.selected_text())
        {
            cx.write_to_clipboard(ClipboardItem::new_string(text));
        } else if self.mode == Mode::Edit
            && let Some(ed) = self.preview.as_ref().and_then(|p| p.editor.as_ref())
        {
            let text = ed.read(cx).selected_text();
            if !text.is_empty() {
                cx.write_to_clipboard(ClipboardItem::new_string(text));
            }
        } else if let Some(text) = self.preview.as_ref().and_then(|p| preview::selection_text(p, self.mode)) {
            cx.write_to_clipboard(ClipboardItem::new_string(text));
        }
    }

    pub(super) fn on_select_all(&mut self, _: &SelectAll, window: &mut Window, cx: &mut Context<Self>) {
        if self.has_modal() || self.typing(window) {
            cx.propagate();
            return;
        }
        if self.preview.as_ref().is_some_and(|p| p.focus.is_focused(window)) {
            cx.propagate();
            return;
        }
        if self.copy_target == CopyTarget::Props
            && let Some(p) = &self.preview
        {
            p.props.select_all();
            cx.notify();
            return;
        }
        if self.copy_target == CopyTarget::Console && self.settings.console && !self.console.log.is_empty() {
            crate::console::select_all(self);
            cx.notify();
            return;
        }
        self.select_all(self.active);
        cx.notify();
    }

    pub(super) fn on_save_edit(&mut self, _: &SaveEdit, _: &mut Window, cx: &mut Context<Self>) {
        if self.has_modal() {
            return;
        }
        if self.mode == Mode::Edit && self.preview.as_ref().is_some_and(preview::has_unsaved) {
            let _ = self.save_text(cx);
            cx.notify();
        } else if self.mode == Mode::Hex && self.preview.as_ref().is_some_and(|p| p.hex_edit.as_ref().is_some_and(|h| h.dirty || h.row_edit.is_some())) {
            preview::save_hex_edit(self, cx);
            cx.notify();
        }
    }

    pub(super) fn on_refresh(&mut self, _: &Refresh, _: &mut Window, cx: &mut Context<Self>) {
        if self.has_modal() {
            return;
        }
        self.refresh(cx);
    }

    pub(super) fn on_console(&mut self, _: &ToggleConsole, _: &mut Window, cx: &mut Context<Self>) {
        if self.has_modal() {
            return;
        }
        self.toggle_console(cx);
    }

    pub(super) fn on_settings(&mut self, _: &OpenSettings, _: &mut Window, cx: &mut Context<Self>) {
        if self.confirm.is_some() || self.pending.is_some() {
            return;
        }
        if self.show_settings {
            self.close_settings(cx);
        } else {
            self.open_settings(cx);
        }
    }

    pub(super) fn on_toggle_big(&mut self, _: &ToggleBig, _: &mut Window, cx: &mut Context<Self>) {
        if self.has_modal() {
            return;
        }
        self.big = !self.big;
        cx.notify();
    }

    /// `Esc`：自顶向下依次关闭模态框、浮层菜单/滑块、全局搜索；常规浏览下仅退出全宽预览或清空多选，不跳出当前目录。
    pub(super) fn on_close(&mut self, _: &CloseOverlay, window: &mut Window, cx: &mut Context<Self>) {
        if self.root_reorder.take().is_some() {
            cx.notify();
            return;
        }
        if self.confirm.is_some() {
            self.confirm = None;
        } else if self.pending.is_some() {
            self.pending = None;
        } else if self.show_settings {
            if self.enc_picker.is_some() {
                self.enc_picker = None;
                window.focus(&self.focus);
            } else {
                self.close_settings(cx);
            }
        } else if self.has_popups() {
            self.close_all_popups();
        } else if self.global.is_some() {
            self.close_search(cx);
            window.focus(&self.focus);
        } else if self.big {
            self.big = false;
        } else if self.focus_preview {
            self.focus_preview = false;
        } else if let Some(c) = self.columns.get_mut(self.active)
            && c.marks.rows.len() > 1
        {
            c.marks.clear();
        }
        cx.notify();
    }

    pub(super) fn on_play(&mut self, _: &PlayPause, window: &mut Window, cx: &mut Context<Self>) {
        if self.has_modal() || self.has_popups() || self.typing(window) {
            cx.propagate();
            return;
        }
        if self.on_layers_focus(window) {
            preview::layers::toggle_selected_eye(self, cx);
            return;
        }
        if let Some(p) = &mut self.preview {
            preview::toggle_play(p);
        }
        cx.notify();
    }
}
