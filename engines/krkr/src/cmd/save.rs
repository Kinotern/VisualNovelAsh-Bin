//! `save`：存档（见 [`crate::save`]）导出成文本和缩略图，改完写回。

use std::path::PathBuf;

use anyhow::Result;
use clap::Subcommand;
use vnab_core::Task;
use vnab_core::log::{Cat, Group, Line, Table, count, path};
use vnab_core::workplace::Text;

use super::{put_total, qty, write_aborted};

use crate::game::{Game, file_name};
use crate::save;

#[derive(Subcommand)]
pub enum SaveCmd {
    /// 存档导出成文本，写到 <工作目录>\save\txt\<存档所在目录>\<存档>.txt（缩略图 <存档>.png）
    Export {
        /// 存档文件或放存档的目录，可多个；默认 <游戏目录>\savedata 和引擎设置（.cf）里写的目录
        files: Vec<PathBuf>,
    },
    /// 工作稿 <工作目录>\save\wk 压回存档，写到 <工作目录>\save\out\<存档所在目录>\<存档>（wk 里没有的先从 save\txt 复制）
    Import {
        /// 存档文件或放存档的目录，可多个；默认 <游戏目录>\savedata 和引擎设置（.cf）里写的目录
        files: Vec<PathBuf>,
    },
}

pub fn run(game: &Game, cmd: SaveCmd, task: &Task) -> Result<()> {
    let (SaveCmd::Export { files } | SaveCmd::Import { files }) = &cmd;
    let list = save::list(game, files)?;
    if matches!(cmd, SaveCmd::Import { .. }) {
        // 两边都没有报错；wk 里没有的先复制过去。
        vnab_core::workplace::wk_dir(&game.work, Text::Save, std::path::Path::new(""), task)?;
    }
    task.stage(tr!("存档", "Saves"), list.len() as u64);
    let mut done = 0;
    let bases = game.bases();
    let mut written = Table::new(&[tr!("存档", "Save"), tr!("输出", "Output")]);
    match cmd {
        SaveCmd::Export { .. } => {
            for p in &list {
                let name = file_name(p);
                let r = task.each(&name, || save::export(game, p))?;
                done += usize::from(r.is_some());
                task.advance(1);
            }
            task.end_quiet();
            let saves = qty(done, "存档", "saves");
            put_total(task, Line::ok(Cat::Export, saves).to(&Text::Save.txt().under(&game.work), &bases));
        }
        SaveCmd::Import { .. } => {
            // 先全量校验并在内存里编回全部存档，0 失败再统一暂存并换名落盘到 save\out。
            let mut prepared: Vec<(&PathBuf, PathBuf, Vec<u8>)> = Vec::new();
            for p in &list {
                let name = file_name(p);
                let r = task.each(&name, || save::prepare_import(game, p, false, task))?;
                if let Some(opt) = r {
                    done += 1;
                    if let Some((out, bytes)) = opt {
                        prepared.push((p, out, bytes));
                    }
                }
                task.advance(1);
            }
            task.end_quiet();
            if !task.errors().is_empty() {
                task.error(Cat::Import, write_aborted(task.errors().len()));
                return task.summary();
            }
            let mut staged: Vec<(&PathBuf, PathBuf, PathBuf)> = Vec::new();
            let cleanup = |list: &[(&PathBuf, PathBuf, PathBuf)]| {
                for (_, tmp, _) in list {
                    let _ = std::fs::remove_file(tmp);
                }
            };
            for (src, out, bytes) in prepared {
                if let Err(e) = task.check() {
                    cleanup(&staged);
                    return Err(e.into());
                }
                let tmp = crate::xp3::temp_path(&out);
                if let Err(e) = crate::fsx::check_writable(&out).and_then(|()| crate::fsx::write(&tmp, &bytes)) {
                    let _ = std::fs::remove_file(&tmp);
                    cleanup(&staged);
                    task.item_failed(file_name(src), &e)?;
                    task.error(Cat::Import, write_aborted(task.errors().len()));
                    return task.summary();
                }
                staged.push((src, tmp, out));
            }
            for (idx, (src, tmp, out)) in staged.iter().enumerate() {
                if let Err(e) = std::fs::rename(tmp, out).map_err(|e| anyhow::Error::new(e).context(trf!("无法写入 {}", "cannot write {}", out.display())))
                {
                    cleanup(&staged[idx..]);
                    task.item_failed(file_name(src), &e)?;
                    return task.summary();
                }
                written.row([path(src, &bases), path(out, &bases)]);
            }
            let n = written.rows.len();
            if n > 0 {
                task.put(Group::new(Line::ok(Cat::Import, trf!("写回 {}", "{} written", qty(n, "存档", "saves")))).with(written));
            }
            let same = done - n;
            let text = if n == 0 {
                trf!("{} 项均无变更", "{} unchanged", count(same))
            } else if same > 0 {
                trf!("写回 {}（{} 项无变更）", "{} written ({} unchanged)", qty(n, "存档", "saves"), count(same))
            } else {
                trf!("写回 {}", "{} written", qty(n, "存档", "saves"))
            };
            put_total(task, Line::ok(Cat::Import, text));
        }
    }
    task.summary()
}
