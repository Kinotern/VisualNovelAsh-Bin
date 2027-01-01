//! Actions only. The main browser column is the sole file list.
use super::{Browser, OpenArchive, choose_output, small};
use crate::theme::*;
use gpui::{prelude::*, *};

pub(in crate::preview) fn actions(this: &Browser, cx: &mut Context<Browser>) -> Option<AnyElement> {
    let column = this.columns.last()?;
    if column.loading || column.error.is_some() {
        return None;
    }
    let archive = OpenArchive::from_column(column.loc.as_ref()?, column.items.first()?)?;
    let save = archive.clone();
    let estimate = archive.estimate().map(|(bytes, _)| human_size(bytes));
    Some(
        div()
            .size_full()
            .px(px(16.))
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap_3()
            .child(div().max_w_full().truncate().font_weight(FontWeight::SEMIBOLD).child(column.title.clone()))
            .when_some(estimate, |d, size| {
                d.child(
                    div()
                        .id("archive-output-estimate")
                        .debug_selector(|| "archive-output-estimate".into())
                        .child(small(trf!("预计解压大小：{size}", "Estimated output: {size}"))),
                )
            })
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_2()
                    .child(
                        chip("extract-open-archive", tr!("解压此包", "Extract archive"), true)
                            .debug_selector(|| "extract-open-archive".into())
                            .on_click(cx.listener(move |_, _, window, cx| choose_output(archive.clone(), true, window, cx))),
                    )
                    .child(
                        chip("save-open-archive", tr!("另存此包", "Save archive"), false)
                            .debug_selector(|| "save-open-archive".into())
                            .on_click(cx.listener(move |_, _, window, cx| choose_output(save.clone(), false, window, cx))),
                    ),
            )
            .into_any_element(),
    )
}
