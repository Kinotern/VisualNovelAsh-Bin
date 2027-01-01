//! Shared input, preset selection and keyboard handling for all archive prompts.
use super::unpack::{UnpackQuestion, UnpackSecret};
use super::{Browser, ExportRequest, password_presets, small, tip};
use crate::input::{InputEvent, TextInput};
use crate::theme::*;
use gpui::{prelude::*, *};
use vnab_archive::archives;

actions!(archive_password, [PreviousPasswordPreset, NextPasswordPreset]);

pub(in crate::preview) fn bind_keys(cx: &mut App) {
    let context = Some("ArchivePassword");
    cx.bind_keys([KeyBinding::new("up", PreviousPasswordPreset, context), KeyBinding::new("down", NextPasswordPreset, context)]);
}

pub(crate) struct PasswordPrompt {
    pub(super) target: PasswordTarget,
    pub(super) input: Entity<TextInput>,
    presets: Result<Vec<password_presets::Preset>, ()>,
    pub(super) selected: Option<usize>,
    pub(super) save_status: Option<bool>,
    scroll: UniformListScrollHandle,
    _subscription: Subscription,
    _observe_input: Subscription,
}

#[derive(Clone)]
pub(super) enum PasswordTarget {
    Extract(ExportRequest),
    Unpack(UnpackQuestion),
    Mount(crate::vfs::Unlock),
}

/// One receiver per window. A detached/stale listing cannot take over focus.
pub(crate) fn listen_for_mounts(window: &Window, cx: &mut Context<Browser>) -> crate::vfs::Questions {
    let (send, receive) = async_channel::bounded::<crate::vfs::Unlock>(1);
    cx.spawn_in(window, async move |weak, cx| {
        while let Ok(question) = receive.recv().await {
            let _ = cx.update(|window, app| {
                let _ = weak.update(app, |this, cx| {
                    if this.unpack_prompt.is_some()
                        || question.task.is_cancelled()
                        || !this.columns.iter().any(|col| col.list_seq == question.seq && col.loading)
                    {
                        return;
                    }
                    this.close_all_popups();
                    prompt_for_target(this, PasswordTarget::Mount(question), window, cx);
                });
            });
        }
    })
    .detach();
    send
}

fn dismiss_password(this: &mut Browser, window: &mut Window, cx: &mut Context<Browser>) {
    this.unpack_prompt = None;
    window.focus(&this.focus);
    cx.notify();
}

fn submit_password(this: &mut Browser, window: &mut Window, cx: &mut Context<Browser>) {
    let Some(prompt) = this.unpack_prompt.as_mut() else { return };
    let input = prompt.input.clone();
    let target = prompt.target.clone();
    if input.read(cx).text().is_empty() {
        return;
    }
    let Some(secret) = input.update(cx, TextInput::take_secret) else { return };
    let Ok(secret) = archives::KnownPassword::new(secret) else { return };
    match target {
        PasswordTarget::Mount(question) => {
            this.unpack_prompt = None;
            let _ = question.reply.send(secret);
        }
        PasswordTarget::Unpack(question) => {
            // Manually entered passwords and unscoped presets belong to this unpack job.
            // A preset restricted to a specific archive/layer must stay on that layer.
            let allow_inner = prompt.selected.is_none_or(|i| prompt.presets.as_ref().ok().and_then(|rows| rows.get(i)).is_some_and(|p| p.reusable));
            this.unpack_prompt = None;
            let _ = question.reply.send((question.destination, UnpackSecret { password: secret, allow_inner }));
        }
        PasswordTarget::Extract(request) => {
            this.unpack_prompt = None;
            request.run(this, Some(secret), cx);
        }
    }
    window.focus(&this.focus);
    cx.notify();
}

pub(super) fn prompt_for_target(this: &mut Browser, request: PasswordTarget, window: &mut Window, cx: &mut Context<Browser>) {
    let (source, archive, layer) = match &request {
        PasswordTarget::Unpack(q) => (q.source.as_path(), q.chain.last().filter(|s| *s == &q.name).map_or("", String::as_str), q.layer),
        PasswordTarget::Mount(q) => {
            (q.source.as_path(), q.name.as_str(), if q.directory { password_presets::Layer::Directory } else { password_presets::Layer::Member })
        }
        PasswordTarget::Extract(r) => (r.archive.source(), r.archive.name(), password_presets::Layer::Directory),
    };
    let carrier = source.file_name().and_then(|s| s.to_str()).unwrap_or_default();
    let presets = password_presets::load(archive, carrier, layer);
    let input = cx.new(|cx| TextInput::new(tr!("输入该层已知密码", "Enter the known password for this layer"), cx).masked());
    let sub = cx.subscribe_in(&input, window, |this, field, event: &InputEvent, window, cx| {
        if this.unpack_prompt.as_mut().is_none_or(|p| p.input != *field) {
            return;
        }
        match event {
            InputEvent::Submitted(_) => submit_password(this, window, cx),
            InputEvent::Dismissed => dismiss_password(this, window, cx),
            _ => {}
        }
    });
    let observe = cx.observe(&input, |this, input, cx| {
        if let Some(p) = this.unpack_prompt.as_mut().filter(|p| p.input == input) {
            if let Some(selected) = p.selected.and_then(|index| p.presets.as_ref().ok()?.get(index))
                && selected.password() != Some(input.read(cx).text())
            {
                p.save_status = None;
                if !selected.reusable {
                    p.selected = None;
                }
            }
            cx.notify();
        }
    });
    window.focus(&input.focus_handle(cx));
    this.unpack_prompt = Some(PasswordPrompt {
        target: request,
        input,
        presets,
        selected: None,
        save_status: None,
        scroll: UniformListScrollHandle::new(),
        _subscription: sub,
        _observe_input: observe,
    });
    cx.notify();
}

fn pick_password(this: &mut Browser, index: usize, window: &mut Window, cx: &mut Context<Browser>) {
    let Some(prompt) = this.unpack_prompt.as_mut() else { return };
    let Some(items) = prompt.presets.as_ref().ok() else { return };
    let Some(item) = items.get(index) else { return };
    let was_filled = prompt.selected.and_then(|i| items.get(i)?.password()).is_some_and(|s| s == prompt.input.read(cx).text());
    prompt.selected = Some(index);
    prompt.save_status = None;
    prompt.input.update(cx, |input, cx| {
        if let Some(password) = item.password() {
            input.fill_secret(password, cx);
            input.select_all_text(cx);
        } else if was_filled {
            input.fill_secret("", cx);
        }
    });
    prompt.scroll.scroll_to_item(index, ScrollStrategy::Center);
    window.focus(&prompt.input.focus_handle(cx));
    cx.notify();
}

fn save_preset(this: &mut Browser, window: &mut Window, cx: &mut Context<Browser>) {
    let Some(p) = this.unpack_prompt.as_mut() else { return };
    let Some(row) = p.selected.and_then(|i| p.presets.as_mut().ok()?.get_mut(i)) else { return };
    let secret = p.input.read(cx).text();
    if !row.reusable || secret.is_empty() {
        return;
    }
    p.save_status = Some(password_presets::save(row, secret).is_ok());
    window.focus(&p.input.focus_handle(cx));
    cx.notify();
}

fn move_password_preset(this: &mut Browser, forward: bool, window: &mut Window, cx: &mut Context<Browser>) {
    let Some(prompt) = this.unpack_prompt.as_mut() else { return };
    let Some(items) = prompt.presets.as_ref().ok().filter(|p| !p.is_empty()) else { return };
    let filled = |row: &password_presets::Preset| row.password().is_some();
    let next = match (prompt.selected, forward) {
        (Some(i), true) => (i + 1).min(items.len() - 1),
        (Some(i), false) => i.saturating_sub(1),
        (None, true) => items.iter().position(filled).unwrap_or(0),
        (None, false) => items.iter().rposition(filled).unwrap_or(items.len() - 1),
    };
    if prompt.selected != Some(next) {
        pick_password(this, next, window, cx);
    }
}

impl PasswordPrompt {
    pub(crate) fn cancelled(&self) -> bool {
        match &self.target {
            PasswordTarget::Unpack(q) => q.task.is_cancelled(),
            PasswordTarget::Mount(q) => q.task.is_cancelled(),
            _ => false,
        }
    }
}

fn change_destination(this: &mut Browser, window: &Window, cx: &mut Context<Browser>) {
    let Some(p) = &this.unpack_prompt else { return };
    let PasswordTarget::Unpack(q) = &p.target else { return };
    let field = p.input.clone();
    let Some(dir) = q.destination.parent() else { return };
    let picker = cx.prompt_for_new_path(dir, q.destination.file_name().and_then(|s| s.to_str()));
    cx.spawn_in(window, async move |weak, cx| {
        let choice = picker.await;
        let _ = cx.update(|window, app| {
            let _ = weak.update(app, |this, cx| {
                let Some(p) = this.unpack_prompt.as_mut().filter(|p| p.input == field) else { return };
                if let Ok(Ok(Some(path))) = choice
                    && let PasswordTarget::Unpack(q) = &mut p.target
                {
                    q.destination = path;
                }
                window.focus(&field.focus_handle(cx));
                cx.notify();
            });
        });
    })
    .detach();
}

pub(crate) fn unpack_dialog(p: &PasswordPrompt, cx: &mut Context<Browser>) -> AnyElement {
    let (title, name, destination) = match &p.target {
        PasswordTarget::Mount(q) => (tr!("打开归档", "Open archive"), q.name.clone(), None),
        PasswordTarget::Unpack(q) => {
            let title = if q.layer == password_presets::Layer::Directory && q.chain.len() > 1 {
                tr!("内层归档还需要密码", "The inner archive also needs a password")
            } else {
                tr!("提取并解包", "Extract and unpack")
            };
            (title, q.name.clone(), Some(q.destination.display().to_string()))
        }
        PasswordTarget::Extract(r) => (tr!("解压此包", "Extract archive"), r.archive.name().to_owned(), None),
    };
    deferred(
        div().absolute().inset_0().bg(rgba(scrim())).flex().items_center().justify_center().occlude().child(
            div()
                .id("unpack-dialog")
                .debug_selector(|| "unpack-dialog".into())
                .w(px(500.))
                .max_w_full()
                .flex()
                .flex_col()
                .gap_2()
                .p(px(16.))
                .bg(rgb(panel()))
                .border_1()
                .border_color(rgb(border()))
                .rounded(px(10.))
                .shadow_lg()
                .child(
                    div().flex().items_center().justify_between().child(div().font_weight(FontWeight::SEMIBOLD).child(title)).child(
                        chip("cancel-unpack", tr!("取消", "Cancel"), false).on_click(cx.listener(|this, _, window, cx| dismiss_password(this, window, cx))),
                    ),
                )
                .when_some(destination, |d, destination| {
                    d.child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(small(tr!("解压到", "Extract to")).flex_none())
                            .child(div().id("unpack-destination").min_w_0().flex_1().truncate().child(destination.clone()).tooltip(tip(destination)))
                            .child(
                                chip("choose-unpack-path", tr!("更改…", "Change…"), false)
                                    .debug_selector(|| "choose-unpack-path".into())
                                    .on_click(cx.listener(|this, _, window, cx| change_destination(this, window, cx))),
                            ),
                    )
                })
                .child(password_panel(name, p, cx)),
        ),
    )
    .with_priority(Z_MODAL)
    .into_any_element()
}

pub(super) fn password_panel(target: String, p: &PasswordPrompt, cx: &mut Context<Browser>) -> Stateful<Div> {
    let items = p.presets.as_deref().unwrap_or_default();
    let labels: Vec<_> = items.iter().map(|preset| (preset.label.clone(), preset.password().is_some())).collect();
    let count = labels.len();
    let selected = p.selected;
    let input = p.input.read(cx).text();
    let can_submit = !input.is_empty();
    let editable = selected.and_then(|i| items.get(i)).filter(|row| row.reusable);
    let weak = cx.entity().downgrade();
    div()
        .id("archive-password-panel")
        .debug_selector(|| "archive-password-panel".into())
        .key_context("ArchivePassword")
        .flex_none()
        .w_full()
        .flex()
        .flex_col()
        .gap(px(6.))
        .mb(px(8.))
        .p(px(10.))
        .rounded(px(6.))
        .border_1()
        .border_color(rgb(border()))
        .bg(rgb(panel()))
        .on_action(cx.listener(|this, _: &PreviousPasswordPreset, window, cx| move_password_preset(this, false, window, cx)))
        .on_action(cx.listener(|this, _: &NextPasswordPreset, window, cx| move_password_preset(this, true, window, cx)))
        .child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(icon(ICON_LOCK, 14., warning()))
                .child(div().flex_none().font_weight(FontWeight::SEMIBOLD).child(tr!("归档密码", "Archive password")))
                .child(
                    div().id("archive-password-target").min_w_0().flex_1().truncate().text_color(rgb(secondary())).child(target.clone()).tooltip(tip(target)),
                ),
        )
        .child(
            div().flex().items_center().gap_2().child(div().flex_1().min_w_0().child(p.input.clone())).child(
                button(
                    "submit-archive-password",
                    if matches!(p.target, PasswordTarget::Extract(_) | PasswordTarget::Unpack(_)) {
                        tr!("解锁并解压", "Unlock and extract")
                    } else {
                        tr!("解锁并打开", "Unlock and open")
                    },
                    can_submit,
                    can_submit,
                )
                .debug_selector(|| "submit-archive-password".into())
                .when(can_submit, |d| d.on_click(cx.listener(|this, _, window, cx| submit_password(this, window, cx)))),
            ),
        )
        .when(count == 0, |d| {
            d.child(small(if p.presets.is_err() {
                tr!("无法读取密码本。手动输入后按 Enter。", "Could not read the password book. Enter a password and press Enter.")
            } else {
                tr!("密码本没有匹配项。手动输入后按 Enter。", "No matching password presets. Enter a password and press Enter.")
            }))
        })
        .when(count > 0, |d| {
            d.child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(div().flex_none().font_weight(FontWeight::SEMIBOLD).child(tr!("密码本", "Password book")))
                    .child(small(tr!("点击或 ↑↓ 选择 · Enter 提交 · Esc 取消", "Click or ↑↓ to select · Enter to submit · Esc to cancel")).truncate()),
            )
            .child(
                div().h(px((count.min(5) as f32) * ROW_H + 2.)).rounded(px(4.)).border_1().border_color(rgb(border())).overflow_hidden().child(
                    crate::scrollbar::list("password-preset-list", count, &p.scroll, move |range, _, _| {
                        range
                            .map(|row| {
                                let (label, filled) = &labels[row];
                                let i = row;
                                let is_selected = selected == Some(i);
                                let weak = weak.clone();
                                div()
                                    .id(("archive-password-preset", i))
                                    .debug_selector(|| format!("archive-password-preset-{i}"))
                                    .h(px(ROW_H))
                                    .pl(px(8.))
                                    .pr(px(crate::scrollbar::GUTTER))
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .cursor_pointer()
                                    .when(is_selected, |d| d.bg(rgb(selected_dim())))
                                    .when(!is_selected, |d| d.hover(|s| s.bg(rgba(hover()))))
                                    .child(div().w(px(14.)).flex_none().text_color(rgb(accent_text())).child(if is_selected { "✓" } else { "" }))
                                    .child(div().flex_1().min_w_0().truncate().child(label.clone()))
                                    .child(
                                        div()
                                            .flex_none()
                                            .text_size(px(11.))
                                            .text_color(rgb(if *filled { accent_text() } else { secondary() }))
                                            .child(if *filled { tr!("可填入", "Ready") } else { tr!("未填写", "Empty") }),
                                    )
                                    .on_click(move |_, window, cx| {
                                        let _ = weak.update(cx, |this, cx| pick_password(this, i, window, cx));
                                    })
                            })
                            .collect::<Vec<_>>()
                    })
                    .size_full(),
                ),
            )
        })
        .when_some(editable, |d, item| {
            let can_save = can_submit && item.password() != Some(input);
            let note = match p.save_status {
                Some(true) => tr!("已保存，按 Enter 继续", "Saved. Press Enter to continue."),
                Some(false) => tr!("保存失败，请检查密码本是否可写", "Could not save. Check write permissions."),
                None if !can_submit => tr!("输入已知密码后可保存到此标签", "Enter a known password to save it to this label."),
                None if !can_save => tr!("已填入，按 Enter 继续", "Filled. Press Enter to continue."),
                None => tr!("仅点击保存才会记住密码", "Only Save remembers this password."),
            };
            d.child(
                div().flex().items_center().gap_2().child(div().min_w_0().flex_1().truncate().child(small(note))).child(
                    button("save-password-label", tr!("保存到标签（明文）", "Save to label (plain text)"), false, can_save)
                        .debug_selector(|| "save-password-label".into())
                        .when(can_save, |d| d.on_click(cx.listener(|this, _, window, cx| save_preset(this, window, cx)))),
                ),
            )
        })
}
