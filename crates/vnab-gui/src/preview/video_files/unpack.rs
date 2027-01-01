//! The direct unpack task is independent of which video is being previewed.
use super::password_presets;
use super::prompt::{PasswordTarget, prompt_for_target};
use crate::app::Browser;
use gpui::{Context, Window};
use std::path::PathBuf;
use std::sync::mpsc::channel;
use vnab_archive::{archives, stego};
use vnab_core::Task;

pub(super) struct UnpackSecret {
    pub password: archives::KnownPassword,
    pub allow_inner: bool,
}

#[derive(Clone)]
pub(super) struct UnpackQuestion {
    pub(super) chain: Vec<String>,
    pub(super) name: String,
    pub(super) source: PathBuf,
    pub(super) destination: PathBuf,
    pub(super) layer: password_presets::Layer,
    pub(super) reply: std::sync::mpsc::Sender<(PathBuf, UnpackSecret)>,
    pub(super) task: Task,
}

fn unpack_single(source: PathBuf, plan: stego::SingleArchive, prompts: async_channel::Sender<UnpackQuestion>, task: &Task) -> anyhow::Result<()> {
    let mut destination = source.with_file_name(archives::extraction_folder_name(&plan.name));
    #[cfg(all(windows, feature = "agent-debug"))]
    if let Some(dir) = crate::agent_debug::SESSION.get() {
        destination = dir.join(archives::extraction_folder_name(&plan.name));
    }
    let ask = |layer, destination: &mut PathBuf| -> anyhow::Result<UnpackSecret> {
        task.check()?;
        let (reply, answer) = channel();
        let question = UnpackQuestion {
            chain: plan.chain.clone(),
            name: plan.name.clone(),
            source: source.clone(),
            destination: destination.clone(),
            layer,
            reply,
            task: task.clone(),
        };
        task.stage(tr!("等待归档密码", "Waiting for archive password"), 0);
        if prompts.send_blocking(question).is_err() {
            task.cancel();
        }
        loop {
            task.check()?;
            match answer.recv_timeout(std::time::Duration::from_millis(100)) {
                Ok((path, password)) => {
                    *destination = path;
                    return Ok(password);
                }
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => task.cancel(),
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
            }
        }
    };
    let member_password = plan.locked_member.then(|| ask(password_presets::Layer::Member, &mut destination)).transpose()?;
    // Known single-layer encryption: prompt before restoring a potentially large video.
    let direct = (plan.locked_contents && !plan.locked_member).then(|| ask(password_presets::Layer::Directory, &mut destination)).transpose()?;
    task.check()?;
    vnab_core::fsx::check_writable(&destination)?;
    anyhow::ensure!(!destination.try_exists()?, "{}", trf!("输出目录已存在，不会覆盖：{}", "Output already exists: {}", destination.display()));
    let (payload, trail) = plan.chain.split_first().ok_or_else(|| anyhow::anyhow!("missing attachment"))?;
    let session = stego::open_archive_session(&source, payload, trail, member_password.as_ref().map(|s| &s.password), task)?;
    let locked = plan.locked_contents
        || match session.members(None, task) {
            Ok(entries) => entries.iter().any(archives::Entry::is_password_protected),
            Err(e) if archives::password_required(&e) => true,
            Err(e) => return Err(e),
        };
    task.check()?;
    // Only the password just accepted for this specific wrapper is eligible.
    // A failed extraction discards its staging directory; keep the open inner ZIP.
    let completed = if let Some(secret) = direct {
        Some(session.extract_contents(&destination, Some(&secret.password), task)?)
    } else if !locked {
        Some(session.extract_contents(&destination, None, task)?)
    } else if let Some(secret) = member_password.filter(|s| s.allow_inner) {
        match session.extract_contents(&destination, Some(&secret.password), task) {
            Ok(count) => Some(count),
            Err(e) if archives::password_required(&e) => None,
            Err(e) => return Err(e),
        }
    } else {
        None
    };
    let count = match completed {
        Some(count) => count,
        None => {
            let secret = ask(password_presets::Layer::Directory, &mut destination)?;
            task.check()?;
            session.extract_contents(&destination, Some(&secret.password), task)?
        }
    };
    task.ok(vnab_core::log::Cat::Export, trf!("已解压 {count} 个文件 → {}", "Extracted {count} files → {}", destination.display()));
    Ok(())
}

/// The task owns the archive and destination. It must not depend on the current
/// preview (the user may right-click an unselected file or browse elsewhere).
pub(crate) fn start_unpack(this: &mut Browser, source: PathBuf, plan: stego::SingleArchive, window: &Window, cx: &mut Context<Browser>) {
    let (send, receive) = async_channel::bounded(1);
    let title = trf!("提取并解包 {}", "Extract and unpack {}", plan.name);
    this.spawn_task_opts(title, false, None, cx, move |task| unpack_single(source, plan, send, task));
    cx.spawn_in(window, async move |weak, cx| {
        while let Ok(question) = receive.recv().await {
            let _ = cx.update(|window, app| {
                let _ = weak.update(app, |this, cx| {
                    if this.unpack_prompt.is_some() || question.task.is_cancelled() {
                        return;
                    }
                    this.close_all_popups();
                    prompt_for_target(this, PasswordTarget::Unpack(question), window, cx);
                });
            });
        }
    })
    .detach();
}
