//! `cfg`：游戏目录里的设置文件（见 [`crate::config`]）导出成文本，改完写回。

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use clap::Subcommand;
use vnab_core::Task;
use vnab_core::log::{Cat, Line};

use crate::config::{self, FILES};
use crate::fsx;
use crate::game::{Game, file_name};
use vnab_core::workplace::{self, CFG_OUT, Text};

#[derive(Subcommand)]
pub enum CfgCmd {
    /// 设置文件 yscfg.dat、yssfs.dat 导出成文本，写到 <工作目录>\cfg\txt\
    Export,
    /// cfg\wk 里改过的设置写成文件，放到 <工作目录>\cfg\out\（wk 里没有的先从 txt 复制）
    Import,
}

/// 游戏目录里有的设置文件（大小不对的处理时报错）。
fn files(game: &Game) -> Result<Vec<PathBuf>> {
    let mut out = Vec::new();
    for p in FILES.iter().map(|n| game.root.join(n)) {
        if p.try_exists().with_context(|| p.display().to_string())? {
            out.push(p);
        }
    }
    Ok(out)
}

/// 一个设置文件的文本叫什么（在 `cfg\txt`、`cfg\wk` 里）。
pub fn text_name(file: &Path) -> PathBuf {
    PathBuf::from(format!("{}.toml", file_name(file)))
}

/// 路径是普通文件：只有不存在算 false，被目录占用或其他 IO 错误都报错。
fn has_file(p: &Path) -> Result<bool> {
    match std::fs::metadata(p) {
        Ok(m) if m.is_file() => Ok(true),
        Ok(_) => bail!("{}", trf!("{} 不是普通文件", "{} is not a regular file", p.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(anyhow::Error::from(e).context(trf!("无法读取 {}", "cannot read {}", p.display()))),
    }
}

/// 校验并组装一个设置文件（不写 `cfg\out`）：返回（改没改, 写到哪, 有改动时的字节）。
/// `override_text` 可传入内存中的 TOML（供界面保存前校验，避免无效编辑污染 `cfg\wk`）。
pub(crate) fn plan_one(game: &Game, file: &Path, override_text: Option<&str>, task: &Task) -> Result<(bool, PathBuf, Option<Vec<u8>>)> {
    let out = game.at(CFG_OUT).join(file_name(file));
    let name = text_name(file);
    let body = match override_text {
        Some(t) => t.to_owned(),
        None => {
            let txt = has_file(&game.at(Text::Cfg.txt()).join(&name))?;
            let wk = has_file(&game.at(Text::Cfg.wk()).join(&name))?;
            if !txt && !wk {
                return Ok((false, out, None));
            }
            let text = workplace::wk_file(&game.work, Text::Cfg, &name, task)?;
            fsx::read_text(&text)?
        }
    };
    let orig = fsx::read(file)?;
    config::to_text(&file_name(file), &orig)?;
    let new = config::from_text(&file_name(file), &body)?;
    let changed = new != orig;
    if changed {
        fsx::check_writable(&out)?;
        Ok((true, out, Some(new)))
    } else {
        Ok((false, out, None))
    }
}

/// 工作稿的文本写成设置文件（wk 里没有的先从 txt 复制）：(改没改, 写到哪)；两边都没有文本、没改时不写。
pub fn import_one(game: &Game, file: &Path, task: &Task) -> Result<(bool, PathBuf)> {
    let (changed, out, bytes) = plan_one(game, file, None, task)?;
    if let Some(bytes) = bytes {
        fsx::write(&out, &bytes)?;
    }
    Ok((changed, out))
}

pub fn run(game: &Game, cmd: &CfgCmd, task: &Task) -> Result<()> {
    let bases = super::bases(game);
    let mut done = 0;
    match cmd {
        CfgCmd::Export => {
            for p in files(game)? {
                task.check()?;
                let name = file_name(&p);
                let out = game.at(Text::Cfg.txt()).join(text_name(&p));
                if task.each(&name, || fsx::write(&out, config::to_text(&name, &fsx::read(&p)?)?.as_bytes()))?.is_some() {
                    task.put(Line::ok(Cat::Export, name).to(&out, &bases));
                    done += 1;
                }
            }
        }
        CfgCmd::Import => {
            let mut ready = Vec::new();
            let mut failed = 0usize;
            for p in files(game)? {
                task.check()?;
                let name = file_name(&p);
                match task.each(&name, || plan_one(game, &p, None, task))? {
                    Some((changed, out, bytes)) => ready.push((name, changed, out, bytes)),
                    None => failed += 1,
                }
            }
            super::out::stop_on_failures(failed, Cat::Import, task)?;
            for (name, changed, out, bytes) in ready {
                if let (true, Some(bytes)) = (changed, bytes) {
                    fsx::write(&out, &bytes)?;
                    task.put(Line::ok(Cat::Import, name).to(&out, &bases));
                    done += 1;
                } else {
                    task.put(Line::info(Cat::Skip, name).value(tr!("无改动，跳过", "Unchanged, skipped")));
                }
            }
        }
    }
    let what = super::qty(done, "设置文件", "configuration files");
    let (cat, text) = match cmd {
        CfgCmd::Export => (Cat::Export, what),
        CfgCmd::Import => (Cat::Import, trf!("写回 {what}", "wrote {what}")),
    };
    task.total(Line::ok(cat, text));
    task.summary()
}
