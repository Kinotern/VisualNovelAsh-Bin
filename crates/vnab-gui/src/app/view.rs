//! 主浏览窗口渲染：顶栏、多栏列表、菜单与起始页。

use super::*;

impl Browser {
    /// 光暗切换（学 GalTranslPP 用的 ElaWidgetTools：先换主题，再从点的地方扩开一个圆，700 ms，InOutSine）。
    pub fn toggle_theme(&mut self, at: Point<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        let old = theme::background();
        let dark = !theme::is_dark();
        theme::set_dark(dark);
        self.settings.dark = dark;
        self.save_settings();
        self.start_ripple(at, old, window);
        cx.refresh_windows();
    }

    /// 虚拟路径开关：当前游戏回到游戏目录那一栏，按新的方式重新列出。
    pub fn toggle_virtual_paths(&mut self, at: Point<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        self.start_ripple(at, theme::background(), window);
        self.guard(cx, |this, cx| {
            this.settings.virtual_paths = !this.settings.virtual_paths;
            this.save_settings();
            this.tool_cache.clear();
            this.clear_cache();
            this.clear_preview(cx);
            // 游戏目录那一栏（第 2 栏）之后的都不对了。
            this.drop_columns(2.min(this.columns.len()));
            if let Some(c) = this.columns.get_mut(1) {
                c.selected = None;
            }
            this.active = this.active.min(this.columns.len().saturating_sub(1));
            this.big = false;
            this.focus_preview = false;
            this.refresh_listings();
            cx.notify();
        });
    }

    fn start_ripple(&mut self, at: Point<Pixels>, old: u32, window: &Window) {
        let size = window.viewport_size();
        let (x, y) = (f32::from(at.x), f32::from(at.y));
        let (w, h) = (f32::from(size.width), f32::from(size.height));
        // 到最远的角的距离。
        let reach = [(0., 0.), (w, 0.), (0., h), (w, h)].iter().map(|(cx, cy): &(f32, f32)| ((cx - x).powi(2) + (cy - y).powi(2)).sqrt()).fold(0., f32::max);
        self.ripple = Some(Ripple { x, y, reach, old, start: Instant::now() });
    }

    /// 切换界面语言：按新语言重建所有已显示界面（关闭菜单、重刷分栏与预览信息行、同步控制台分类列及已打开的查看器窗口）。
    pub fn set_language(&mut self, zh: bool, cx: &mut Context<Self>) {
        self.guard(cx, move |this, cx| {
            vnab_core::i18n::set_zh(zh);
            this.settings.lang = vnab_core::i18n::lang_code().to_owned();
            this.save_settings();
            this.filter.update(cx, |f, cx| f.set_placeholder(tr!("筛选", "Filter"), cx));
            this.search.update(cx, |f, cx| f.set_placeholder(tr!("查找", "Find"), cx));
            this.cmd.update(cx, |f, cx| f.set_placeholder(tr!("输入命令，回车运行（↑↓ 历史）", "Type a command, Enter runs it (↑↓ history)"), cx));
            this.log_search.update(cx, |f, cx| f.set_placeholder(tr!("搜索日志", "Search the log"), cx));
            this.address
                .input
                .update(cx, |f, cx| f.set_placeholder(tr!("输入路径，回车转到（Tab 补全）", "Type a path, Enter goes there (Tab completes)"), cx));
            if let Some((_, input)) = &this.enc_picker {
                input.update(cx, |f, cx| f.set_placeholder(tr!("筛选：名字、语言或代码页号", "Filter: name, language or code page"), cx));
            }
            if let Some(g) = &this.global {
                g.input.update(cx, |f, cx| {
                    f.set_placeholder(tr!("搜索当前游戏：名字、文本、反汇编、十六进制", "Search the game: names, text, disassembly, hex"), cx);
                });
                g.target_input.update(cx, |f, cx| {
                    f.set_placeholder(tr!("搜索对象筛选（正则，如 \\.tlg$ 或 ^scenario/）", "Target filter (regex, e.g. \\.tlg$ or ^scenario/)"), cx);
                });
            }
            if let Some(c) = this.columns.get_mut(0) {
                c.title = tr!("起始位置", "Places").to_owned();
            }
            if let Some(p) = &mut this.preview {
                preview::refresh_language(p, cx);
            }
            // 清空字体注册失败缓存，使重切语言后能用新语言重新报错或重读。
            preview::font::clear_failed_reg();
            // 通知所有已打开的立绘查看器同步刷新标题、占位符与状态。
            crate::viewer::bump_language();
            // 菜单、工具、引擎给的名字（虚拟文件夹、信息行）都是按旧语言做的：关掉、重取、重新打开游戏并重解当前预览。
            this.close_all_popups();
            this.reload_all(true, cx);
            cx.refresh_windows();
            cx.notify();
        });
    }

    pub(super) fn column_header(&self, d: usize, cx: &mut Context<Self>) -> Div {
        let Some(col) = self.columns.get(d) else { return div() };
        let marked = col.marks.rows.len();
        let busy = self.column_busy(col);
        // 读取中（或游戏后台恢复中）：栏头只有栏名和底边的细进度条；阶段、百分比在顶栏的全局任务进度里。
        let progress = busy.as_ref().map(|(t, s)| (t.snapshot(), *s));
        let status = if busy.is_some() {
            String::new()
        } else if col.deep_loading {
            tr!("正在找子文件夹…", "Searching subfolders…").to_owned()
        } else if marked > 1 {
            trf!("已选 {marked} 个", "{marked} selected")
        } else if col.view.len() != col.source().len() || col.deep_active() {
            format!("{}/{}", col.view.len(), col.source().len())
        } else {
            col.view.len().to_string()
        };
        let sort_label = match col.sort.key {
            SortKey::Name => tr!("名称", "Name"),
            SortKey::Date => tr!("日期", "Date"),
            SortKey::Size => tr!("大小", "Size"),
            SortKey::Kind => tr!("类型", "Kind"),
        };
        let arrow = if col.sort.desc { "↓" } else { "↑" };
        let full = col.loc.as_ref().map_or_else(|| col.title.clone(), Loc::name);
        let mut h = div()
            .h(px(30.))
            .px(px(8.))
            .flex()
            .items_center()
            .gap_2()
            .overflow_hidden()
            .border_b_1()
            .border_color(rgb(border()))
            .text_size(px(11.5))
            .text_color(rgb(secondary()))
            .child(
                div()
                    .id(("col-title", col.id))
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .child(col.title.clone())
                    .tooltip(move |_, cx| tip(full.clone(), cx)),
            )
            // 数量标签固定不收缩，窄栏下由标题省略让位，避免与排序控件重叠。
            .when(!status.is_empty(), |h| h.child(div().flex_none().whitespace_nowrap().px(px(5.)).rounded(px(4.)).bg(rgb(control())).child(status)));
        if let Some((p, started)) = &progress {
            // 标题栏底边上的细进度条（不知道总数的是来回扫的一段）。
            h = h.relative().child(div().absolute().left_0().right_0().bottom_0().child(crate::console::progress_bar(p.fraction(), *started, 2.)));
        }
        if d > 0 {
            if col.has_images() {
                let thumbs_on = self.settings.image_thumbs;
                let tip_thumbs = if thumbs_on {
                    tr!("切换回列表视图", "Switch back to list view")
                } else {
                    tr!("切换到缩略图网格视图（直接从列表看图）", "Switch to thumbnail grid view")
                };
                h = h.child(
                    div()
                        .id(("col-thumbs", col.id))
                        .flex_none()
                        .h(px(20.))
                        .px(px(5.))
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded(px(4.))
                        .cursor_pointer()
                        .when(thumbs_on, |s| s.bg(rgb(accent())).text_color(rgb(on_accent())))
                        .when(!thumbs_on, |s| s.hover(|s| s.bg(rgba(hover()))))
                        .child(theme::icon(ICON_PICTURE, 12., if thumbs_on { on_accent() } else { secondary() }))
                        .tooltip(move |_, cx| tip(tip_thumbs, cx))
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_click(cx.listener(|this, _, _, cx| this.toggle_image_thumbs(cx))),
                );
            }
            let sort_cell = col.sort_anchor.clone();
            let sort_cell_click = col.sort_anchor.clone();
            h = h.child(
                div()
                    .id(("col-sort", col.id))
                    .relative()
                    .flex_none()
                    .px(px(5.))
                    .rounded(px(4.))
                    .cursor_pointer()
                    .whitespace_nowrap()
                    .hover(|s| s.bg(rgba(hover())))
                    .child(canvas(move |b, _, _| sort_cell.set(b), |_, (), _, _| {}).absolute().inset_0())
                    .child(format!("{sort_label}{arrow}"))
                    .tooltip(|_, cx| tip(tr!("排序方式", "Sort order"), cx))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                            cx.stop_propagation();
                            let anchor = crate::menu::MenuAnchor::below_or_cursor(sort_cell_click.get(), ev.position);
                            this.open_sort_menu(d, anchor, cx);
                        }),
                    ),
            );
        }
        h
    }

    pub(super) fn column_view(&self, d: usize, width: f32, cx: &mut Context<Self>) -> AnyElement {
        let Some(col) = self.columns.get(d) else { return div().into_any_element() };
        let active = d == self.active;
        let n = col.view.len();
        let thumb_mode = d > 0 && self.settings.image_thumbs && col.has_images();
        let grid_cols = thumbs::grid_cols(width);
        let list: AnyElement = if thumb_mode {
            let grid_rows = n.div_ceil(grid_cols);
            crate::scrollbar::list(
                ("col-grid", col.id),
                grid_rows,
                &col.scroll,
                cx.processor(move |this, range: std::ops::Range<usize>, _w, cx| {
                    let mut rows = Vec::with_capacity(range.len());
                    let Some((col_len, col_game, deep_active)) = this.columns.get(d).map(|c| (c.view.len(), c.game.clone(), c.deep_active())) else {
                        return rows;
                    };
                    let quiet = this.has_popups();
                    for gr in range {
                        let mut line = div().id(("g-row", gr)).h(px(thumbs::TILE_ROW_H)).pb(px(thumbs::TILE_GAP)).flex().gap(px(thumbs::TILE_GAP));
                        for ci in 0..grid_cols {
                            let row = gr * grid_cols + ci;
                            if row >= col_len {
                                line = line.child(div().flex_1().min_w_0());
                                continue;
                            }
                            let Some((item, selected)) =
                                this.columns.get(d).and_then(|c| c.item(row).map(|it| (it.clone(), c.selected == Some(row) || c.marks.contains(row))))
                            else {
                                line = line.child(div().flex_1().min_w_0());
                                continue;
                            };
                            let active_sel = selected && d == this.active;
                            let is_img = item.kind == ItemKind::File && item.tag.media == vnab_core::browse::Media::Image;
                            let name = if deep_active { item.loc.name() } else { item.name.clone() };
                            let unused = item.tag.refs == vnab_core::browse::Refs::Unused;
                            let hashed = item.tag.hashed;
                            let origin = item.tag.origin.clone();
                            let side = match (item.kind, item.count) {
                                (_, Some(c)) => c.to_string(),
                                (ItemKind::File | ItemKind::Archive, _) if item.size > 0 => theme::human_size(item.size),
                                _ => String::new(),
                            };
                            let mut tip_text = item.loc.name();
                            if !side.is_empty() {
                                tip_text = format!("{tip_text}  ({side})");
                            }
                            if unused {
                                tip_text.push_str(tr!("\n游戏没有引用它", "\nThe game does not reference it"));
                            }
                            if hashed {
                                tip_text.push_str(tr!(
                                    "\n名字是哈希，尚未匹配到原名：封包里只存了名字哈希，并非未引用",
                                    "\nHashed name (original name not matched): the archive stores only name hashes; this does not mean unreferenced"
                                ));
                            }
                            if let Some(o) = &origin {
                                tip_text = format!("{tip_text}\n{}：{}", o.label, o.detail);
                                if o.missing {
                                    tip_text.push_str(tr!("\n游戏里没有这个文件", "\nThe game does not have this file"));
                                }
                            }
                            let thumb_el: AnyElement = if is_img {
                                match this.thumbs.get_or_request(&item, col_game.clone(), &this.settings) {
                                    thumbs::ThumbState::Ready(img) => gpui::img(img.clone()).size_full().object_fit(ObjectFit::Contain).into_any_element(),
                                    thumbs::ThumbState::Loading => div()
                                        .size_full()
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .child(theme::icon(ICON_PICTURE, 20., tertiary()))
                                        .into_any_element(),
                                    thumbs::ThumbState::Failed(err) => {
                                        tip_text = format!("{tip_text}\n{}：{err}", tr!("缩略图加载失败", "Thumbnail failed"));
                                        div()
                                            .size_full()
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .child(theme::icon(ICON_PLACEHOLDER, 20., tertiary()))
                                            .into_any_element()
                                    }
                                }
                            } else {
                                div()
                                    .size_full()
                                    .flex()
                                    .flex_col()
                                    .items_center()
                                    .justify_center()
                                    .gap(px(2.))
                                    .child(div().text_size(px(20.)).child(nav::icon(&item)))
                                    .when(!side.is_empty(), |s| s.child(div().text_size(px(10.)).text_color(rgb(tertiary())).child(side)))
                                    .into_any_element()
                            };
                            let badge = origin.as_ref().map(|o| {
                                let same = o.is_update_same();
                                let label = if o.missing {
                                    tr!("缺失", "missing")
                                } else if same {
                                    tr!("同原版", "same")
                                } else {
                                    o.label.as_str()
                                };
                                div()
                                    .absolute()
                                    .top(px(3.))
                                    .right(px(3.))
                                    .px(px(4.))
                                    .py(px(1.))
                                    .rounded(px(3.))
                                    .bg(rgba(if o.missing {
                                        (danger() << 8) | 0xD0
                                    } else if same {
                                        (panel() << 8) | 0xC8
                                    } else {
                                        (accent() << 8) | 0xD8
                                    }))
                                    .text_size(px(9.5))
                                    .text_color(rgb(if same && !o.missing { secondary() } else { on_accent() }))
                                    .child(label.to_owned())
                            });
                            let name_color = if active_sel {
                                if unused { on_accent_muted() } else { on_accent() }
                            } else if unused {
                                tertiary()
                            } else if hashed {
                                secondary()
                            } else {
                                text()
                            };
                            let preview_box = div()
                                .relative()
                                .w_full()
                                .h(px(86.))
                                .rounded(px(4.))
                                .overflow_hidden()
                                .bg(rgb(control()))
                                .when(is_img, |s| s.child(canvas(|_, _, _| {}, |b, _, w, _| theme::paint_checker(w, b, true)).absolute().inset_0()))
                                .child(div().relative().size_full().p(px(2.)).when(unused, |s| s.opacity(0.45)).child(thumb_el))
                                .children(badge);
                            let card = div()
                                .id(("tile", row))
                                .debug_selector(|| format!("row:{d}:{row}"))
                                .flex_1()
                                .min_w_0()
                                .h_full()
                                .p(px(4.))
                                .flex()
                                .flex_col()
                                .gap(px(3.))
                                .rounded(px(6.))
                                .border_1()
                                .border_color(if active_sel {
                                    gpui::Hsla::from(rgb(accent()))
                                } else if selected {
                                    gpui::Hsla::from(rgb(selected_dim()))
                                } else {
                                    gpui::Hsla::from(rgba(0))
                                })
                                .when(selected, |s| s.bg(rgb(if d == this.active { theme::selected() } else { selected_dim() })))
                                .when(!selected, |s| s.hover(|s| s.bg(rgba(hover()))))
                                .child(preview_box)
                                .child(
                                    div()
                                        .w_full()
                                        .h(px(18.))
                                        .overflow_hidden()
                                        .whitespace_nowrap()
                                        .text_ellipsis()
                                        .text_size(px(11.))
                                        .text_center()
                                        .text_color(rgb(name_color))
                                        .when(hashed, |s| s.italic())
                                        .child(name),
                                )
                                .when(!quiet, |s| s.tooltip(move |_, cx| tip(tip_text.clone(), cx)))
                                .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, _| this.row_down = true))
                                .on_click(cx.listener(move |this, ev: &ClickEvent, _w, cx| this.click_row(d, row, ev, cx)))
                                .on_mouse_down(
                                    MouseButton::Right,
                                    cx.listener(move |this, ev: &MouseDownEvent, _w, cx| {
                                        cx.stop_propagation();
                                        this.open_menu(d, row, ev.position, cx);
                                    }),
                                );
                            line = line.child(card);
                        }
                        rows.push(line);
                    }
                    rows
                }),
            )
            .flex_1()
            .pl(px(6.))
            .pr(px(crate::scrollbar::GUTTER))
            .py(px(4.))
            .into_any_element()
        } else {
            crate::scrollbar::list(
                ("col", col.id),
                n,
                &col.scroll,
                cx.processor(move |this, range: std::ops::Range<usize>, _w, cx| {
                    let mut rows = Vec::new();
                    let Some(col) = this.columns.get(d) else { return rows };
                    for row in range {
                        let Some(item) = col.item(row) else { continue };
                        let selected = col.marks.contains(row) || (col.selected == Some(row) && (d != 0 || col.marks.rows.is_empty()));
                        let side = match (item.kind, item.count) {
                            (_, Some(c)) => c.to_string(),
                            (ItemKind::File | ItemKind::Archive, _) if item.size > 0 => theme::human_size(item.size),
                            _ => String::new(),
                        };
                        let container = model::is_container(item);
                        let icon = div().flex().items_center().gap_1().text_size(px(11.)).child(nav::icon(item)).when(crate::vfs::locked(&item.loc), |d| {
                            d.child(div().id(("locked-member", row)).debug_selector(|| format!("video-file-locked:{}", item.name)).child(theme::icon(
                                ICON_LOCK,
                                11.,
                                warning(),
                            )))
                        });
                        // 虚拟文件夹图标附加虚线下划线以区分实体目录。
                        let icon = if item.kind == ItemKind::Group { icon.border_b_1().border_dashed().border_color(rgb(tertiary())) } else { icon };
                        let mut tip_text = match (d, &item.loc) {
                            (0, Loc::Path(p)) => p.display().to_string(),
                            _ => item.loc.name(),
                        };
                        let name = if col.deep_active() { item.loc.name() } else { item.name.clone() };
                        // 没被游戏引用的：像 Windows 的隐藏文件那样淡化（图标和名字）。
                        let unused = item.tag.refs == vnab_core::browse::Refs::Unused;
                        if unused {
                            tip_text.push_str(tr!("\n游戏没有引用它", "\nThe game does not reference it"));
                        }
                        // 名字是没恢复的哈希：斜体可读次色 + 独立“哈希”小标签（与“未引用”的整体淡化区分开），悬停写明。
                        let hashed = item.tag.hashed;
                        if hashed {
                            tip_text.push_str(tr!(
                                "\n名字是哈希，尚未匹配到原名：封包里只存了名字哈希，并非未引用",
                                "\nHashed name (original name not matched): the archive stores only name hashes; this does not mean unreferenced"
                            ));
                        }
                        // 来源（如 update / update · 同原版）：行尾的小标签，缺失的标红。
                        let origin = item.tag.origin.clone();
                        if let Some(o) = &origin {
                            tip_text = format!("{tip_text}\n{}：{}", o.label, o.detail);
                            if o.missing {
                                tip_text.push_str(tr!("\n游戏里没有这个文件", "\nThe game does not have this file"));
                            }
                        }
                        // 有菜单开着时不出悬停提示（不盖住菜单）。
                        let quiet = this.has_popups();
                        let active_sel = selected && d == this.active;
                        let name_color = if active_sel {
                            if unused { on_accent_muted() } else { on_accent() }
                        } else if unused {
                            tertiary()
                        } else if hashed {
                            secondary()
                        } else {
                            text()
                        };
                        let meta_color = if active_sel { on_accent_muted() } else { tertiary() };
                        let hash_badge = (hashed && origin.is_none()).then(|| {
                            div()
                                .flex_none()
                                .px(px(4.))
                                .rounded(px(3.))
                                .border_1()
                                .border_color(rgb(if active_sel { on_accent_muted() } else { border() }))
                                .text_size(px(10.))
                                .text_color(rgb(if active_sel { on_accent_muted() } else { secondary() }))
                                .child(tr!("哈希", "hash"))
                        });
                        let tag_el = origin.map(|o| {
                            let same = !o.missing && o.is_update_same();
                            let changed_update = !o.missing && !same && (o.label == "update" || o.label.ends_with(" · update"));
                            let label = if o.missing { format!("{} · {}", o.label, tr!("缺失", "missing")) } else { o.label };
                            div()
                                .flex_none()
                                .px(px(4.))
                                .rounded(px(3.))
                                .border_1()
                                .border_color(if o.missing {
                                    gpui::Hsla::from(rgb(danger()))
                                } else if active_sel {
                                    gpui::Hsla::from(rgb(on_accent_muted()))
                                } else if changed_update {
                                    gpui::Hsla::from(rgba((accent() << 8) | 0x88))
                                } else {
                                    gpui::Hsla::from(rgb(border()))
                                })
                                .text_size(px(10.))
                                .text_color(rgb(if o.missing {
                                    danger()
                                } else if active_sel {
                                    if same { on_accent_muted() } else { on_accent() }
                                } else if same {
                                    tertiary()
                                } else if changed_update {
                                    accent_text()
                                } else {
                                    secondary()
                                }))
                                .when(same && !active_sel, |d| d.opacity(0.68))
                                .child(label)
                        });
                        let reorder_handle = if d == 0 && col.filter.is_empty() {
                            match &item.loc {
                                Loc::Path(path) => {
                                    let path = path.clone();
                                    Some(
                                        div()
                                            .id(("root-grip", row))
                                            .flex_none()
                                            .w(px(14.))
                                            .text_size(px(13.))
                                            .text_color(rgb(if selected { on_accent_muted() } else { tertiary() }))
                                            .cursor(CursorStyle::OpenHand)
                                            .child("⠿")
                                            .tooltip(|_, cx| tip(tr!("拖动调整顺序", "Drag to reorder"), cx))
                                            .on_mouse_down(
                                                MouseButton::Left,
                                                cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                                                    cx.stop_propagation();
                                                    this.root_marquee = None;
                                                    this.root_reorder = Some(RootReorder { path: path.clone(), start: ev.position, slot: row, moved: false });
                                                }),
                                            )
                                            .on_click(|_, _, cx| cx.stop_propagation()),
                                    )
                                }
                                _ => None,
                            }
                        } else {
                            None
                        };
                        let dragging = this.root_reorder.as_ref().is_some_and(|r| r.moved && matches!(&item.loc, Loc::Path(p) if p == &r.path));
                        rows.push(
                            div()
                                .id(row)
                                .h(px(ROW_H))
                                .debug_selector(|| format!("row:{d}:{row}"))
                                .px(px(8.))
                                .flex()
                                .items_center()
                                .gap(px(6.))
                                .text_size(px(12.5))
                                .rounded(px(4.))
                                .when(selected, |s| s.bg(rgb(if d == this.active { theme::selected() } else { selected_dim() })))
                                .when(!selected, |s| s.hover(|s| s.bg(rgba(hover()))))
                                .when(dragging, |s| s.opacity(0.5))
                                .children(reorder_handle)
                                .child(icon.when(active_sel, |s| s.text_color(rgb(on_accent()))).when(unused, |s| s.opacity(0.45)))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .overflow_hidden()
                                        .whitespace_nowrap()
                                        .text_ellipsis()
                                        .text_color(rgb(name_color))
                                        .when(hashed, |s| s.italic())
                                        .child(name),
                                )
                                .children(hash_badge)
                                .children(tag_el)
                                .child(div().text_size(px(10.5)).text_color(rgb(meta_color)).child(side))
                                .when(container, |s| s.child(div().text_color(rgb(meta_color)).child("›")))
                                .when(!quiet, |s| s.tooltip(move |_, cx| tip(tip_text.clone(), cx)))
                                .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, _| this.row_down = true))
                                .on_click(cx.listener(move |this, ev: &ClickEvent, _w, cx| this.click_row(d, row, ev, cx)))
                                .on_mouse_down(
                                    MouseButton::Right,
                                    cx.listener(move |this, ev: &MouseDownEvent, _w, cx| {
                                        cx.stop_propagation();
                                        this.open_menu(d, row, ev.position, cx);
                                    }),
                                ),
                        );
                    }
                    rows
                }),
            )
            .flex_1()
            .pl(px(4.))
            .pr(px(crate::scrollbar::GUTTER))
            .py(px(2.))
            .into_any_element()
        };
        let hint = |t: &str| div().p_3().text_size(px(12.)).text_color(rgb(secondary())).child(t.to_owned()).into_any_element();
        let body = if let Some((busy_task, busy_started)) = self.column_busy(col) {
            // 读取或后台恢复完成前不提前渲染视图，避免半成品列表和误判标记；只显示当前阶段、进度条和停止按钮。
            let p = busy_task.snapshot();
            let text = if p.reported() { p.text() } else { tr!("读取中…", "Loading…").to_owned() };
            let full = text.clone();
            let stopping = busy_task.is_cancelled();
            let cancel_task = busy_task.clone();
            div()
                .p_3()
                .flex()
                .flex_col()
                .gap_2()
                .text_size(px(12.))
                .text_color(rgb(secondary()))
                .child(div().id(("col-progress", col.id)).truncate().child(text).tooltip(move |_, cx| tip(full.clone(), cx)))
                .child(crate::console::progress_bar(p.fraction(), busy_started, 4.))
                .child(
                    div().flex().child(
                        button(("col-stop", col.id), if stopping { tr!("正在停止…", "Stopping…") } else { tr!("停止", "Stop") }, false, !stopping)
                            // 拦截冒泡，避免非活跃栏点击“停止”先触发空白处点选导致要连点两次。
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .on_click(cx.listener(move |_this, _, _, cx| {
                                cancel_task.cancel();
                                cx.notify();
                            })),
                    ),
                )
                .into_any_element()
        } else if let Some(e) = &col.error {
            let color = if col.cancelled { secondary() } else { danger() };
            div().p_2().text_size(px(12.)).text_color(rgb(color)).child(e.clone()).into_any_element()
        } else if n == 0 && !col.loading && !col.deep_loading {
            if col.source().is_empty() { hint(tr!("空", "Empty")) } else { hint(tr!("没有匹配的项", "Nothing matches")) }
        } else {
            list
        };
        // 双击列表的空白处（所有行下方，不含行左右边距与滚动条槽）：取消这一栏的选择并返回此栏列表（单次触碰不触发，防止误操作）。
        let marquee = if d == 0 {
            self.root_marquee.as_ref().filter(|m| m.moved).map(|m| {
                let bounds = col.scroll.0.borrow().base_handle.bounds();
                let (x0, x1) = (f32::from(m.start.x), f32::from(m.end.x));
                let (y0, y1) = (f32::from(m.start.y), f32::from(m.end.y));
                let left = x0.min(x1) - f32::from(bounds.left());
                let top = y0.min(y1) - f32::from(bounds.top());
                let width = (x0 - x1).abs();
                let height = (y0 - y1).abs();
                div().absolute().left(px(left)).top(px(top)).w(px(width)).h(px(height)).border_1().border_color(rgb(accent())).bg(rgba((accent() << 8) | 0x33))
            })
        } else {
            None
        };
        let drop_marker = if d == 0 {
            self.root_reorder.as_ref().filter(|r| r.moved).map(|r| {
                let off = col.scroll.0.borrow().base_handle.offset();
                let y = f32::from(off.y) + 2. + r.slot as f32 * ROW_H;
                div().absolute().left(px(4.)).right(px(crate::scrollbar::GUTTER + 4.)).top(px(y)).h(px(2.)).rounded(px(1.)).bg(rgb(accent()))
            })
        } else {
            None
        };
        let body = div()
            .id(("col-body", col.id))
            .relative()
            .flex_1()
            .min_h_0()
            .overflow_hidden()
            .flex()
            .flex_col()
            .child(body)
            .children(marquee)
            .children(drop_marker)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                    let was_row = std::mem::take(&mut this.row_down);
                    if d == 0
                        && !was_row
                        && ev.click_count == 1
                        && !this.has_popups()
                        && !this.settings.mouse_pan
                        && let Some(c) = this.columns.first()
                    {
                        let bounds = c.scroll.0.borrow().base_handle.bounds();
                        if ev.position.x >= bounds.left()
                            && ev.position.x < bounds.right() - px(crate::scrollbar::GUTTER)
                            && ev.position.y >= bounds.top()
                            && ev.position.y < bounds.bottom()
                        {
                            this.root_marquee = Some(RootMarquee {
                                start: ev.position,
                                end: ev.position,
                                additive: ev.modifiers.control,
                                original: if c.marks.rows.is_empty() { c.selected.into_iter().collect() } else { c.marks.rows.clone() },
                                moved: false,
                            });
                            return;
                        }
                    }
                    if !should_click_blank(was_row, ev.click_count, this.has_popups(), ev.modifiers.control || ev.modifiers.shift) {
                        return;
                    }
                    let is_blank = this.columns.get(d).is_some_and(|c| {
                        if this.column_busy(c).is_some() {
                            return false;
                        }
                        let (bounds, off) = {
                            let st = c.scroll.0.borrow();
                            (st.base_handle.bounds(), st.base_handle.offset())
                        };
                        let in_grid = d > 0 && this.settings.image_thumbs && c.has_images();
                        let (rows_n, row_h) =
                            if in_grid { (c.view.len().div_ceil(thumbs::grid_cols(c.width)), thumbs::TILE_ROW_H) } else { (c.view.len(), ROW_H) };
                        click_in_column_blank(f32::from(ev.position.y), f32::from(bounds.top()), f32::from(bounds.size.height), f32::from(off.y), rows_n, row_h)
                    });
                    if is_blank {
                        this.click_blank(d, cx);
                    }
                }),
            );
        let col_box = div()
            .id(("column", col.id))
            .w(px(width))
            .h_full()
            .overflow_hidden()
            .flex_none()
            .flex()
            .flex_col()
            .when(active, |s| s.bg(rgba(active_tint())))
            .child(self.column_header(d, cx))
            .when(active, |s| s.child(div().px(px(6.)).py(px(4.)).child(self.filter.clone())))
            .child(body)
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, ev: &MouseDownEvent, _, cx| this.open_column_menu(d, crate::menu::MenuAnchor::Cursor(ev.position), cx)),
            );
        // 独立的列间分隔拖拽条：位于滚动条之外，拖滚动条滑块绝不会误拖栏宽。
        let divider = div()
            .id(("col-resize", col.id))
            .relative()
            .w(px(5.))
            .h_full()
            .flex_none()
            .flex()
            .justify_center()
            .cursor_col_resize()
            .hover(|s| s.bg(rgba(hover())))
            .child(div().w(px(1.)).h_full().bg(rgb(border())))
            .child(crate::touch::no_pan_overlay())
            .on_drag(ResizeDrag, |_, _, _, cx| cx.new(|_| Blank))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                    let w0 = this.columns.get(d).map_or(COLUMN_W, |c| c.width);
                    this.drag = Some(Drag::Column { d, x0: f32::from(ev.position.x), w0 });
                    cx.stop_propagation();
                }),
            )
            .on_click(cx.listener(move |this, ev: &ClickEvent, _, cx| {
                if ev.click_count() >= 2 {
                    let thumbs_on = this.settings.image_thumbs;
                    if let Some(c) = this.columns.get_mut(d) {
                        c.width = if d > 0 && thumbs_on && c.has_images() { thumbs::THUMB_DEFAULT_COL_W } else { COLUMN_W };
                        cx.notify();
                    }
                }
            }));
        div().h_full().flex_none().flex().child(col_box).child(divider).into_any_element()
    }

    /// 点击列表行：Ctrl / Shift 扩展多选，双击文件切换全宽预览。
    pub(super) fn click_row(&mut self, d: usize, row: usize, ev: &ClickEvent, cx: &mut Context<Self>) {
        if self.columns.get(d).is_some_and(|c| self.column_busy(c).is_some()) {
            return;
        }
        let m = ev.modifiers();
        if m.control || m.shift {
            if let Some(c) = self.columns.get_mut(d) {
                let cur = c.selected;
                c.marks.click(row, m.control, m.shift, cur);
                c.selected = Some(row);
            }
            self.set_active(d, cx);
            cx.notify();
            return;
        }
        let clicked = self.columns.get(d).and_then(|c| c.item(row)).cloned();
        let openable = clicked.as_ref().is_some_and(model::is_openable_file);
        let is_file = clicked.as_ref().is_some_and(|i| !model::is_container(i));
        // 双击带内嵌文件的 exe / dll：在下一栏展开内嵌文件；双击普通文件：进入全幅预览（再双击预览的标题栏、Esc、‹ 退出）。
        if ev.click_count() >= 2
            && openable
            && let Some(item) = clicked
        {
            self.open_embedded_file(d, Some(row), &item, cx);
            return;
        }
        if ev.click_count() >= 2 && is_file {
            self.big = true;
            cx.notify();
            return;
        }
        if let Some(c) = self.columns.get_mut(d) {
            let cur = c.selected;
            c.marks.click(row, false, false, cur);
        }
        self.select(d, row, cx);
    }

    /// 点在一栏的空白处：这一栏不选任何一项，后面的栏收起，预览变空。
    pub(super) fn click_blank(&mut self, d: usize, cx: &mut Context<Self>) {
        self.guard(cx, move |this, cx| {
            this.drop_columns((d + 1).min(this.columns.len()));
            if let Some(c) = this.columns.get_mut(d) {
                c.selected = None;
                c.marks.clear();
            }
            this.set_active(d.min(this.columns.len().saturating_sub(1)), cx);
            this.focus_preview = false;
            this.clear_preview(cx);
            cx.notify();
        });
    }

    /// 渲染窗口唯一的活跃浮动弹层（统一菜单或动画竖向滑块），全部经由 `crate::menu` 渲染。
    pub(super) fn render_popup(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        match &self.popup {
            Some(menu::BrowserPopup::Menu { state, .. }) => Some(crate::menu::render_menu(
                "browser-menu-scrim",
                state,
                |this: &mut Browser, _, _| this.close_all_popups(),
                |this: &mut Browser, idx, cx| {
                    if let Some(menu::BrowserPopup::Menu { state, .. }) = &mut this.popup
                        && state.highlighted != Some(idx)
                    {
                        state.highlighted = Some(idx);
                        cx.notify();
                    }
                },
                |this: &mut Browser, action, window, cx| this.menu_action(action, window, cx),
                cx,
            )),
            Some(menu::BrowserPopup::Slider { field, anchor }) => preview::image::slider_popup(self, *field, *anchor, cx),
            None => None,
        }
    }

    /// 确认框（全部移除这类）。
    pub(super) fn confirm_dialog(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(c) = &self.confirm else { return div().into_any_element() };
        deferred(
            div().absolute().inset_0().bg(rgba(scrim())).flex().items_center().justify_center().occlude().child(
                div()
                    .w(px(440.))
                    .flex()
                    .flex_col()
                    .gap_3()
                    .p(px(18.))
                    .bg(rgb(panel()))
                    .border_1()
                    .border_color(rgb(border()))
                    .rounded(px(10.))
                    .shadow_lg()
                    .child(div().font_weight(FontWeight::SEMIBOLD).child(c.title.clone()))
                    .child(div().text_size(px(12.)).text_color(rgb(secondary())).child(c.text.clone()))
                    .child(
                        div()
                            .flex()
                            .gap_2()
                            .justify_end()
                            .child(
                                button("confirm-cancel", tr!("取消", "Cancel"), false, true)
                                    .on_click(cx.listener(|this, _, _, cx| this.resolve_confirm(false, cx))),
                            )
                            .child(
                                button("confirm-ok", c.ok.clone(), false, true)
                                    .text_color(rgb(theme::danger()))
                                    .on_click(cx.listener(|this, _, _, cx| this.resolve_confirm(true, cx))),
                            ),
                    ),
            ),
        )
        .with_priority(Z_MODAL)
        .into_any_element()
    }

    /// “未保存修改”确认对话框。
    pub(super) fn pending_dialog(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let target = self.preview.as_ref().and_then(|p| p.content.edit.as_ref()).map(|e| e.saved.display().to_string()).unwrap_or_default();
        deferred(
            div().absolute().inset_0().bg(rgba(scrim())).flex().items_center().justify_center().occlude().child(
                div()
                    .w(px(460.))
                    .flex()
                    .flex_col()
                    .gap_3()
                    .p(px(18.))
                    .bg(rgb(panel()))
                    .border_1()
                    .border_color(rgb(border()))
                    .rounded(px(10.))
                    .shadow_lg()
                    .child(div().font_weight(FontWeight::SEMIBOLD).child(tr!("有未保存的修改", "Unsaved changes")))
                    .child(div().text_size(px(12.)).text_color(rgb(secondary())).child(trf!(
                        "切换前要保存到 {} 吗？",
                        "Save them to {} before switching?",
                        vnab_core::text::truncate_start(&target, 60)
                    )))
                    .child(
                        div()
                            .flex()
                            .gap_2()
                            .justify_end()
                            .child(
                                button("pend-cancel", tr!("取消", "Cancel"), false, true)
                                    .on_click(cx.listener(|this, _, _, cx| this.resolve_pending(None, cx))),
                            )
                            .child(
                                button("pend-discard", tr!("不保存", "Don't save"), false, true)
                                    .on_click(cx.listener(|this, _, _, cx| this.resolve_pending(Some(false), cx))),
                            )
                            .child(
                                button("pend-save", tr!("保存", "Save"), true, true)
                                    .on_click(cx.listener(|this, _, _, cx| this.resolve_pending(Some(true), cx))),
                            ),
                    ),
            ),
        )
        .with_priority(Z_MODAL)
    }

    /// 尚未添加起始目录时的空白起始页。
    pub(super) fn start_page(&self, cx: &mut Context<Self>) -> AnyElement {
        div()
            .flex_1()
            .min_h_0()
            .flex()
            .items_center()
            .justify_center()
            .child(
                div()
                    .w(px(520.))
                    .p(px(28.))
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap_3()
                    .rounded(px(14.))
                    .border_2()
                    .border_dashed()
                    .border_color(rgb(dashed()))
                    .child(
                        div().text_size(px(16.)).font_weight(FontWeight::SEMIBOLD).child(tr!("把游戏文件夹或文件拖进来", "Drop a game folder or a file here")),
                    )
                    .child(div().text_size(px(12.)).text_color(rgb(secondary())).child(tr!(
                        "也可以用下面的按钮打开；打开过的文件夹会留在起始位置里。",
                        "Or use the buttons below; opened folders stay in the places list."
                    )))
                    .child(
                        div()
                            .flex()
                            .gap_2()
                            .child(
                                button("start-open", tr!("打开文件夹…", "Open folder…"), true, true)
                                    .on_click(cx.listener(|this, _, _, cx| this.pick(false, cx))),
                            )
                            .child(button("start-file", tr!("文件…", "File…"), false, true).on_click(cx.listener(|this, _, _, cx| this.pick(true, cx)))),
                    ),
            )
            .into_any_element()
    }

    pub(super) fn drop_overlay(can_import: bool) -> impl IntoElement {
        let hint = if can_import {
            tr!(
                "拖到右侧预览区导入 / 替换当前项；拖到左侧列表栏打开文件夹 / 文件",
                "Drop onto the preview to import / replace the current item; drop onto the columns to open a folder / file"
            )
        } else {
            tr!("松开鼠标，打开这个文件夹 / 文件", "Release to open this folder / file")
        };
        deferred(
            div().absolute().inset_0().p(px(16.)).bg(rgba(scrim())).child(
                div()
                    .size_full()
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(px(14.))
                    .border_2()
                    .border_dashed()
                    .border_color(rgb(accent()))
                    .text_size(px(16.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(hint),
            ),
        )
        .with_priority(Z_MODAL)
    }

    pub(super) fn on_drag_move(&mut self, ev: &DragMoveEvent<ResizeDrag>, window: &mut Window, cx: &mut Context<Self>) {
        let pos = ev.event.position;
        match self.drag {
            Some(Drag::Column { d, x0, w0 }) => {
                if let Some(c) = self.columns.get_mut(d) {
                    c.width = (w0 + f32::from(pos.x) - x0).clamp(nav::COLUMN_DRAG_MIN, nav::COLUMN_DRAG_MAX);
                }
            }
            Some(Drag::Console { y0, h0 }) => {
                let max = (f32::from(window.viewport_size().height) - 160.).clamp(CONSOLE_MIN, CONSOLE_MAX);
                self.settings.console_height = (h0 - (f32::from(pos.y) - y0)).clamp(CONSOLE_MIN, max);
            }
            Some(Drag::LogSelect { .. }) | None => return,
        }
        cx.notify();
    }

    /// 鼠标框选只作用于起始位置；行号按滚动偏移换算，不触发目录打开。
    pub(super) fn move_root_marquee(&mut self, pos: Point<Pixels>, cx: &mut Context<Self>) {
        let Some(m) = &mut self.root_marquee else { return };
        m.end = pos;
        if !m.moved && (f32::from(pos.x - m.start.x).abs() >= 4. || f32::from(pos.y - m.start.y).abs() >= 4.) {
            m.moved = true;
        }
        if !m.moved {
            return;
        }
        let Some(col) = self.columns.first_mut() else { return };
        let (bounds, off) = {
            let st = col.scroll.0.borrow();
            (st.base_handle.bounds(), st.base_handle.offset())
        };
        let left = f32::from(m.start.x.min(m.end.x));
        let right = f32::from(m.start.x.max(m.end.x));
        let list_left = f32::from(bounds.left());
        let list_right = f32::from(bounds.right()) - crate::scrollbar::GUTTER;
        let rows = if right >= list_left && left < list_right {
            marquee_rows(f32::from(m.start.y), f32::from(m.end.y), f32::from(bounds.top()), f32::from(bounds.bottom()), f32::from(off.y), col.view.len())
        } else {
            BTreeSet::new()
        };
        col.marks.rows = if m.additive { m.original.union(&rows).copied().collect() } else { rows };
        col.marks.anchor = col.marks.rows.iter().next().copied();
        cx.notify();
    }

    /// 左侧把手拖动期间更新插入位置，正式顺序只在松开鼠标后写入设置。
    pub(super) fn move_root_reorder(&mut self, pos: Point<Pixels>, cx: &mut Context<Self>) {
        let Some(r) = &mut self.root_reorder else { return };
        if !r.moved && (f32::from(pos.x - r.start.x).abs() >= 4. || f32::from(pos.y - r.start.y).abs() >= 4.) {
            r.moved = true;
        }
        if !r.moved {
            return;
        }
        let Some(col) = self.columns.first() else { return };
        let (bounds, off) = {
            let st = col.scroll.0.borrow();
            (st.base_handle.bounds(), st.base_handle.offset())
        };
        r.slot = root_drop_slot(f32::from(pos.y), f32::from(bounds.top()), f32::from(off.y), col.view.len());
        cx.notify();
    }

    pub(super) fn finish_root_reorder(&mut self, pos: Point<Pixels>, cx: &mut Context<Self>) {
        let Some(r) = self.root_reorder.take() else { return };
        let Some(col) = self.columns.first() else { return };
        if !r.moved || !col.filter.is_empty() || !col.scroll.0.borrow().base_handle.bounds().contains(&pos) {
            cx.notify();
            return;
        }
        if move_root_to_slot(&mut self.settings.roots, &r.path, r.slot) {
            self.save_settings();
            self.reload_roots();
        }
        cx.notify();
    }

    pub(super) fn end_drag(&mut self) {
        self.root_marquee = None;
        if let Some(Drag::Console { .. }) = self.drag.take() {
            self.save_settings();
        }
    }
}

impl Render for Browser {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        crate::touch::begin_frame(window);
        let vw = f32::from(window.viewport_size().width);
        let main = if self.settings.roots.is_empty() && self.columns.len() <= 1 {
            self.preview_bounds.set(Bounds::default());
            self.start_page(cx)
        } else {
            // 分栏布局：全宽预览时不显示分栏；专注预览模式隐藏祖先栏仅保留最内层文件列表栏；窄窗时从左侧依次压缩并隐藏。
            let has_preview = self.preview.is_some() || self.preview_loading || self.preview_error.is_some();
            let col_start = visible_column_start(self.columns.len(), has_preview, self.focus_preview);
            let collapsed_sidebar = self.big && has_preview;
            let strip = if collapsed_sidebar {
                let rail_chars: Vec<String> = tr!("列表", "List").chars().map(|c| c.to_string()).collect();
                div()
                    .id("sidebar-collapsed-rail")
                    .flex_none()
                    .w(px(26.))
                    .h_full()
                    .flex()
                    .flex_col()
                    .items_center()
                    .pt(px(8.))
                    .gap(px(2.))
                    .bg(rgb(panel()))
                    .border_r_1()
                    .border_color(rgb(border()))
                    .cursor_pointer()
                    .hover(|s| s.bg(rgba(hover())).text_color(rgb(text())))
                    .text_size(px(11.5))
                    .text_color(rgb(secondary()))
                    .child("»")
                    .children(rail_chars.into_iter().map(|c| div().child(c)))
                    .tooltip(|_, cx| tip(tr!("展开侧边文件列表（Esc / F11）", "Show file list sidebar (Esc / F11)"), cx))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.big = false;
                        cx.notify();
                    }))
            } else {
                let indices: Vec<usize> = if self.big { Vec::new() } else { (col_start..self.columns.len()).collect() };
                let widths: Vec<f32> = indices.iter().filter_map(|&d| self.columns.get(d).map(|c| c.width)).collect();
                let avail = (vw - nav::preview_reserve(vw)).max(nav::COLUMN_MIN);
                let (first, fitted) = nav::fit_columns(&widths, avail, nav::COLUMN_MIN);
                let columns: Vec<AnyElement> = indices.iter().skip(first).zip(fitted).map(|(&d, w)| self.column_view(d, w, cx)).collect();
                div().id("strip").h_full().flex().flex_none().children(columns)
            };
            let preview_el = crate::preview::view(self, window, cx);
            let bounds_cell = self.preview_bounds.clone();
            let bounds_probe = canvas(move |b, _, _| bounds_cell.set(b), |_, (), _, _| {}).absolute().inset_0();
            let preview = div()
                .id("preview-pane")
                .relative()
                .flex_1()
                .min_w(px(300.))
                .h_full()
                .overflow_hidden()
                .child(bounds_probe)
                .child(preview_el)
                .on_drop(cx.listener(|this, paths: &ExternalPaths, _, cx| {
                    cx.stop_propagation();
                    this.dropped_on_preview(paths.paths().to_vec(), cx);
                }))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, _, _| {
                        this.copy_target = CopyTarget::Preview;
                    }),
                );
            div().flex_1().min_h_0().flex().child(strip).child(preview).into_any_element()
        };
        let mut root = div()
            .id("browser")
            .key_context("Browser")
            .track_focus(&self.focus)
            .capture_key_down(cx.listener(Self::on_capture_key_down))
            .on_action(cx.listener(Self::on_up))
            .on_action(cx.listener(Self::on_down))
            .on_action(cx.listener(Self::on_select_up))
            .on_action(cx.listener(Self::on_select_down))
            .on_action(cx.listener(Self::on_home))
            .on_action(cx.listener(Self::on_end))
            .on_action(cx.listener(Self::on_page_up))
            .on_action(cx.listener(Self::on_page_down))
            .on_action(cx.listener(Self::on_right))
            .on_action(cx.listener(Self::on_enter))
            .on_action(cx.listener(Self::on_back))
            .on_action(cx.listener(Self::on_copy))
            .on_action(cx.listener(Self::on_select_all))
            .on_action(cx.listener(Self::on_save_edit))
            .on_action(cx.listener(Self::on_refresh))
            .on_action(cx.listener(Self::on_console))
            .on_action(cx.listener(Self::on_settings))
            .on_action(cx.listener(Self::on_close))
            .on_action(cx.listener(Self::on_play))
            .on_action(cx.listener(Self::on_toggle_big))
            .on_action(cx.listener(Self::on_global_find))
            .on_action(cx.listener(Self::on_toggle_props))
            .on_action(cx.listener(Self::on_edit_address))
            .on_action(cx.listener(Self::on_complete_address))
            .on_drop(cx.listener(|this, paths: &ExternalPaths, window, cx| {
                let list = paths.paths().to_vec();
                if this.preview.is_some() && this.preview_bounds.get().contains(&window.mouse_position()) {
                    this.dropped_on_preview(list, cx);
                } else {
                    this.dropped(list, cx);
                }
            }))
            .on_drag_move(cx.listener(Self::on_drag_move))
            .on_mouse_move(cx.listener(|this, ev: &MouseMoveEvent, _, cx| {
                this.move_root_marquee(ev.position, cx);
                this.move_root_reorder(ev.position, cx);
            }))
            .capture_any_mouse_up(cx.listener(|this, ev: &MouseUpEvent, _, cx| {
                if ev.button == MouseButton::Left {
                    this.finish_root_reorder(ev.position, cx);
                }
                this.end_drag();
                cx.notify();
            }))
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|this, ev: &MouseUpEvent, _, cx| {
                    this.finish_root_reorder(ev.position, cx);
                    this.end_drag();
                    if let Some(p) = &mut this.preview {
                        p.drag = None;
                        if let Some(l) = &mut p.layers {
                            l.drag_end();
                        }
                    }
                    cx.notify();
                }),
            )
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    if this.has_popups() {
                        this.close_all_popups();
                        cx.notify();
                    }
                }),
            )
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .bg(rgb(background()))
            .text_color(rgb(text()))
            .font_family(UI_FONT)
            .text_size(px(13.))
            .child(self.toolbar(vw, window, cx))
            .child(main)
            .child(crate::console::view(self, window, cx));
        if self.global.is_some() {
            root = root.child(self.search_panel(cx));
        }
        if let Some(pop) = self.render_popup(cx) {
            root = root.child(pop);
        }
        if self.show_settings {
            root = root.child(crate::settings_view::view(self, cx));
        }
        if self.pending.is_some() {
            root = root.child(self.pending_dialog(cx));
        }
        if self.confirm.is_some() {
            root = root.child(self.confirm_dialog(cx));
        }
        if let Some(prompt) = &self.unpack_prompt {
            root = root.child(preview::unpack_dialog(prompt, cx));
        }
        if cx.has_active_drag() && self.drag.is_none() {
            let can_import = self.preview.as_ref().is_some_and(|p| p.game.is_some() && p.import_actions.iter().any(|a| a.needs_path));
            root = root.child(Self::drop_overlay(can_import));
        }
        if let Some(r) = &self.ripple {
            match r.frame() {
                Some((radius, alpha)) => {
                    root = root.child(
                        deferred(
                            div()
                                .absolute()
                                .left(px(r.x - radius))
                                .top(px(r.y - radius))
                                .size(px(radius * 2.))
                                .rounded(px(radius))
                                .bg(rgba((r.old << 8) | u32::from(alpha))),
                        )
                        .with_priority(Z_RIPPLE),
                    );
                }
                None => self.ripple = None,
            }
        }
        root
    }
}

/// 光暗、虚拟路径切换的过渡：一个从点的地方扩开、同时变淡的圆，颜色是换之前的背景。
/// 照 ElaWidgetTools（GalTranslPP 用的界面库）的主题动画：700 ms、InOutSine、半径从 0 到离最远的角的距离。
/// 它是先截下旧窗口、在圆里挖掉；GPUI 截不了窗口，这里用旧背景色的圆一边扩开一边变淡，效果相近。
pub struct Ripple {
    pub x: f32,
    pub y: f32,
    pub reach: f32,
    /// 旧的背景色（RGB）。
    pub old: u32,
    pub start: Instant,
}

impl Ripple {
    pub const MS: f32 = 700.;

    /// 这一帧的半径和不透明度（0–255）；过渡完了是 None。
    #[must_use]
    pub fn frame(&self) -> Option<(f32, u8)> {
        let t = self.start.elapsed().as_secs_f32() * 1000. / Self::MS;
        if t >= 1. {
            return None;
        }
        let e = -((std::f32::consts::PI * t).cos() - 1.) / 2.;
        Some((self.reach * e, ((1. - e) * 200.) as u8))
    }
}

/// 点在栏内容区时，只有点在所有已列出行的下方空白处才算空白点击（行左右边距与滚动条槽不算）。
fn click_in_column_blank(click_y: f32, list_top: f32, list_height: f32, scroll_y: f32, rows: usize, row_h: f32) -> bool {
    if rows == 0 || list_height <= 0.0 {
        return true;
    }
    let rows_bottom = list_top + scroll_y + 2.0 + rows as f32 * row_h;
    click_y >= rows_bottom
}

/// 起始位置框选命中的可见行；行顶的 2 px 内边距与滚动偏移和列表绘制一致。
fn marquee_rows(start_y: f32, end_y: f32, list_top: f32, list_bottom: f32, scroll_y: f32, count: usize) -> BTreeSet<usize> {
    let low = start_y.min(end_y).max(list_top);
    let high = start_y.max(end_y).min(list_bottom);
    if high <= low {
        return BTreeSet::new();
    }
    (0..count)
        .filter(|&row| {
            let top = list_top + scroll_y + 2. + row as f32 * ROW_H;
            top < high && top + ROW_H > low
        })
        .collect()
}

/// 鼠标 Y 轴落在哪两个根目录之间；中线前后分别插入该行前或后。
fn root_drop_slot(y: f32, list_top: f32, scroll_y: f32, count: usize) -> usize {
    (((y - list_top - scroll_y - 2.) / ROW_H + 0.5).floor() as isize).clamp(0, count as isize) as usize
}

fn move_root_to_slot(roots: &mut Vec<PathBuf>, path: &Path, slot: usize) -> bool {
    let Some(index) = roots.iter().position(|p| p == path) else { return false };
    if slot > roots.len() {
        return false;
    }
    let target = if slot > index { slot - 1 } else { slot };
    if target == index {
        return false;
    }
    let path = roots.remove(index);
    roots.insert(target, path);
    true
}

/// 空白处返回该栏列表需要双击，且不能来自行内冒泡、菜单打开或修饰键多选。
fn should_click_blank(was_row: bool, click_count: usize, menu_open: bool, has_modifier: bool) -> bool {
    !was_row && click_count >= 2 && !menu_open && !has_modifier
}

/// 计算导航区首个可见分栏索引：专注预览模式下隐藏 `0..(col_count - 1)` 祖先栏，仅保留最内层文件栏（`col_count - 1`）。
#[must_use]
pub(super) fn visible_column_start(col_count: usize, has_preview: bool, focus_preview: bool) -> usize {
    if focus_preview && has_preview && col_count > 1 { col_count - 1 } else { 0 }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;
    use std::path::PathBuf;

    use super::{ROW_H, click_in_column_blank, marquee_rows, move_root_to_slot, root_drop_slot, should_click_blank, visible_column_start};

    #[test]
    fn root_marquee_uses_scrolled_visible_rows() {
        let top = 100.;
        let hit = marquee_rows(top + 4., top + ROW_H + 4., top, top + ROW_H * 3., -ROW_H, 4);
        assert_eq!(hit, BTreeSet::from([1, 2]));
        assert_eq!(marquee_rows(top - 20., top - 2., top, top + 100., 0., 4), BTreeSet::new());
    }

    #[test]
    fn root_reorder_uses_drop_slot_and_preserves_other_paths() {
        let mut roots = vec![PathBuf::from("A"), PathBuf::from("B"), PathBuf::from("C")];
        assert_eq!(root_drop_slot(100. + 2. + ROW_H * 0.6, 100., 0., 3), 1);
        assert_eq!(root_drop_slot(100. + 2. + ROW_H * 1.6, 100., 0., 3), 2);
        assert_eq!(root_drop_slot(100. + 2. + ROW_H * 0.6, 100., -ROW_H, 3), 2);
        assert!(move_root_to_slot(&mut roots, &PathBuf::from("B"), 0));
        assert_eq!(roots, vec![PathBuf::from("B"), PathBuf::from("A"), PathBuf::from("C")]);
        assert!(!move_root_to_slot(&mut roots, &PathBuf::from("B"), 0));
        assert!(move_root_to_slot(&mut roots, &PathBuf::from("B"), 3));
        assert_eq!(roots, vec![PathBuf::from("A"), PathBuf::from("C"), PathBuf::from("B")]);
        assert!(!move_root_to_slot(&mut roots, &PathBuf::from("missing"), 1));
        assert!(!move_root_to_slot(&mut roots, &PathBuf::from("A"), 4));
    }

    #[test]
    fn focus_preview_keeps_only_innermost_column() {
        assert_eq!(visible_column_start(4, true, true), 3);
        assert_eq!(visible_column_start(2, true, true), 1);
        assert_eq!(visible_column_start(1, true, true), 0);
        assert_eq!(visible_column_start(0, true, true), 0);
        assert_eq!(visible_column_start(4, false, true), 0);
        assert_eq!(visible_column_start(4, true, false), 0);
    }

    #[test]
    fn column_blank_click_ignores_row_margins() {
        let top = 100.0;
        let h = 400.0;
        // 3 行占据 y = 102..102 + 3 * ROW_H：点在行侧边边距/滚动条槽不算空白。
        assert!(!click_in_column_blank(top + 10.0, top, h, 0.0, 3, ROW_H));
        assert!(!click_in_column_blank(top + 2.0 + 3.0 * ROW_H - 1.0, top, h, 0.0, 3, ROW_H));
        // 点在最后一行下方才算空白。
        assert!(click_in_column_blank(top + 2.0 + 3.0 * ROW_H + 1.0, top, h, 0.0, 3, ROW_H));
        // 行很多且滚过一部分时，可视区域内所有 y 都在行范围内，不算空白。
        assert!(!click_in_column_blank(top + 350.0, top, h, -200.0, 50, ROW_H));
        // 空列表点任意位置都算空白。
        assert!(click_in_column_blank(top + 10.0, top, h, 0.0, 0, ROW_H));
    }

    #[test]
    fn blank_click_requires_double_click() {
        assert!(!should_click_blank(false, 1, false, false));
        assert!(should_click_blank(false, 2, false, false));
        assert!(!should_click_blank(true, 2, false, false));
        assert!(!should_click_blank(false, 2, true, false));
        assert!(!should_click_blank(false, 2, false, true));
    }
}
