//! Dialogs and actions for the main column browser. Navigation lives in app and vfs.
use std::path::PathBuf;

use super::{password_presets, small, tip};
use crate::app::Browser;
use crate::vfs::OpenArchive;
use gpui::{Context, Window};
use vnab_archive::archives;

mod prompt;
#[cfg(test)]
mod tests;
mod unpack;
mod view;

pub(super) use prompt::bind_keys;
pub(crate) use prompt::{PasswordPrompt, listen_for_mounts, unpack_dialog};
pub(crate) use unpack::start_unpack;
pub(super) use view::actions;

#[derive(Clone)]
struct ExportRequest {
    archive: OpenArchive,
    target: PathBuf,
    extract: bool,
}

impl ExportRequest {
    fn run(self, this: &mut Browser, password: Option<archives::KnownPassword>, cx: &mut Context<Browser>) {
        let title = if self.extract { tr!("解压此包", "Extract archive") } else { tr!("另存此包", "Save archive") };
        this.spawn_task_opts(format!("{title} · {}", self.archive.name()), false, None, cx, move |task| {
            if self.extract
                && let Some((bytes, count)) = self.archive.estimate()
            {
                archives::check_extraction_space(&self.target, bytes, count)?;
            }
            let session = self.archive.session(task)?;
            if self.extract {
                session.extract_contents(&self.target, password.as_ref(), task)?;
            } else {
                session.save_original(&self.target, task)?;
            }
            task.ok(vnab_core::log::Cat::Export, self.target.display().to_string());
            Ok(())
        });
    }
}

fn choose_output(archive: OpenArchive, extract: bool, window: &Window, cx: &mut Context<Browser>) {
    let dir = archive.source().parent().map_or_else(std::env::temp_dir, crate::app::existing_dir);
    let name = archive.name().rsplit(['/', '\\']).next().unwrap_or("archive");
    let choice = cx.prompt_for_new_path(&dir, Some(if extract { archives::extraction_folder_name(name) } else { name }));
    cx.spawn_in(window, async move |weak, cx| {
        let Ok(Ok(Some(target))) = choice.await else { return };
        let _ = cx.update(|window, app| {
            let _ = weak.update(app, |this, cx| {
                let request = ExportRequest { archive, target, extract };
                if extract && request.archive.locked() {
                    prompt::prompt_for_target(this, prompt::PasswordTarget::Extract(request), window, cx);
                } else {
                    request.run(this, None, cx);
                }
            });
        });
    })
    .detach();
}
