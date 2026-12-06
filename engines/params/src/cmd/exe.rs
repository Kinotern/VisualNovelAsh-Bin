//! `vnab params exe …`：主程序里写死的数据。

use std::path::PathBuf;

use anyhow::{Context, Result};
use clap::Subcommand;

use super::game::GameCtx;
use crate::exe::ExeData;
use vnab_core::Task;
use vnab_core::log::{Cat, Group, Line, Pairs, count};

#[derive(Subcommand)]
pub enum ExeCmd {
    /// 从主程序（Start.exe 等，原版和汉化版都读，内容必须一样）静态提取写死的数据，导出 TOML
    Export {
        /// 输出 TOML，默认 <工作目录>\analysis\exe.toml
        #[arg(short, long, value_name = "文件")]
        out: Option<PathBuf>,
    },
}

pub fn run(game: &mut GameCtx, cmd: ExeCmd, task: &Task) -> Result<()> {
    match cmd {
        ExeCmd::Export { out } => {
            let root = game.root()?;
            let d = ExeData::from_game(root)?;
            let out = out.unwrap_or_else(|| game.dir(vnab_core::workplace::ANALYSIS_EXE));
            crate::fsx::write(&out, d.to_toml()?.as_bytes()).with_context(|| out.display().to_string())?;
            let progs = d.program.iter().map(|p| p.file.as_str()).collect::<Vec<_>>().join(" · ");
            let mut kv = Pairs::new("");
            if !progs.is_empty() {
                kv.add(tr!("主程序", "Program"), progs.clone());
            }
            kv.add(tr!("变量名", "Variables"), trf!("{}（系统变量 {}）", "{} ({} system)", count(d.variables.names.len()), count(d.variables.system)));
            kv.add(tr!("文本窗设置", "Text windows"), count(d.text_window.len()));
            if !d.title_button.is_empty() {
                kv.add(tr!("标题按钮", "Title buttons"), count(d.title_button.len()));
            }
            if !d.music_button.is_empty() {
                kv.add(tr!("音乐鉴赏按钮", "Music buttons"), count(d.music_button.len()));
            }
            for a in &d.absent {
                let label = match a.kind {
                    "title_button" => tr!("标题界面", "Title screen"),
                    "music_button" => tr!("音乐鉴赏", "Music room"),
                    other => other,
                };
                kv.add(label, a.reason.clone());
            }
            let head = Line::info(Cat::Read, tr!("主程序内嵌数据", "Executable embedded data")).value(progs);
            task.put(Group::new(head).all().open().with(kv));
            task.total(Line::ok(Cat::Export, tr!("主程序内嵌数据", "Executable embedded data")).to(&out, &game.bases()));
        }
    }
    Ok(())
}
