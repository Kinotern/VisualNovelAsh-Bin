//! `save`：存档（见 [`crate::save`]）解开成变量、缩略图、内存存档，改完压回去。

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail, ensure};
use clap::Subcommand;
use vnab_core::Task;
use vnab_core::log::{Cat, Line, count, items};

use crate::fsx;
use crate::game::{Game, ext_of, file_name, stem};
use crate::save::Save;
use vnab_core::workplace::{self, SAVE_OUT, Text};

#[derive(Subcommand)]
pub enum SavCmd {
    /// 存档解开，写到 <工作目录>\save\txt\<存档名>\（变量 save.toml、图片 编号.png、内存存档 mem\）
    Export {
        /// 存档文件或放存档的目录，可多个；默认照 yssfs.dat（没有它就是 <游戏目录>\save）
        files: Vec<PathBuf>,
        /// 读取编码（auto 或任一编码名，如 cp932、gbk、utf-8、windows-1252、936），auto 为试出来的（全部正文都能解开、和引擎 exe 的双字节字符表匹配的唯一一种）
        #[arg(long, value_name = "编码", default_value = "auto")]
        encoding: String,
    },
    /// save\wk 里改过的变量、图片压回存档，写到 <工作目录>\save\out\<存档名>（wk 里没有的先从 txt 复制）
    Import {
        /// 存档文件或放存档的目录，可多个；默认照 yssfs.dat（没有它就是 <游戏目录>\save）
        files: Vec<PathBuf>,
    },
}

/// 游戏把存档放在哪（0x4669E8）：`yssfs.dat` 的第 21 个 u32，没有这个文件就是游戏目录的 `save`。
/// 放在别处的要用 exe 里的公司名、游戏名拼路径，读不出来，要写明。
fn folder(game: &Game) -> Result<PathBuf> {
    let p = game.root.join(crate::config::FILES[1]);
    let place = match std::fs::read(&p) {
        Ok(b) => crate::config::save_folder(&b).with_context(|| p.display().to_string())?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => 0,
        Err(e) => return Err(e).with_context(|| trf!("无法读取 {}", "cannot read {}", p.display())),
    };
    ensure!(
        place == 0,
        "{}",
        trf!(
            "yssfs.dat 里存档放在“{}”，公司名、游戏名在 exe 里：把存档文件或目录写在命令后面",
            "yssfs.dat puts the saves in \"{}\", whose names are in the executable; give the save files or folder on the command line",
            crate::config::save_folder_name(place).unwrap_or_default()
        )
    );
    Ok(game.root.join("save"))
}

/// 路径是目录：只有不存在算 false，被普通文件占用或其他 IO 错误都报错。
fn has_dir(p: &Path) -> Result<bool> {
    match std::fs::metadata(p) {
        Ok(m) if m.is_dir() => Ok(true),
        Ok(_) => bail!("{}", trf!("{} 不是目录", "{} is not a directory", p.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(anyhow::Error::from(e).context(trf!("无法读取 {}", "cannot read {}", p.display()))),
    }
}

/// 要处理的存档：没写就是游戏放存档的目录（没有这个目录就没有存档）。
fn saves(game: &Game, files: &[PathBuf]) -> Result<Vec<PathBuf>> {
    let default = files.is_empty();
    let list = if default { vec![folder(game)?] } else { files.to_vec() };
    let mut out = Vec::new();
    for p in list {
        match std::fs::metadata(&p) {
            Ok(m) if m.is_dir() => {
                let bad = || trf!("无法读取 {}", "cannot read {}", p.display());
                for e in std::fs::read_dir(&p).with_context(bad)? {
                    let f = e.with_context(bad)?.path();
                    if f.is_file() && ext_of(&file_name(&f)) == "sd" {
                        out.push(f);
                    }
                }
            }
            Ok(_) if !default => out.push(p),
            Ok(_) => bail!("{}", trf!("{} 不是目录", "{} is not a directory", p.display())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound && default => {}
            Err(_) if !default => out.push(p),
            Err(e) => return Err(anyhow::Error::from(e).context(trf!("无法读取 {}", "cannot read {}", p.display()))),
        }
    }
    out.sort();
    let mut seen = std::collections::HashMap::new();
    for p in &out {
        if let Some(other) = seen.insert(stem(p).to_lowercase(), p) {
            bail!("{}", trf!("{} 和 {} 会解到同一个目录", "{} and {} would be decoded to the same folder", other.display(), p.display()));
        }
    }
    Ok(out)
}

/// 一个存档解开到哪里（`txt` 是导出的原稿，`wk` 是工作稿）。
pub fn dir_of(game: &Game, text: workplace::Dir, file: &Path) -> PathBuf {
    game.at(text).join(stem(file))
}

/// 校验并组装一个存档（不写 `save\out`）：返回（改了几处, 目标路径, 有改动时的字节）。
/// `override_toml` 可传入内存中的 `save.toml`（供界面保存前校验，避免无效编辑污染 `save\wk`）。
pub(crate) fn plan_one(game: &Game, file: &Path, override_toml: Option<&str>, task: &Task) -> Result<(usize, PathBuf, Option<Vec<u8>>)> {
    let out = game.at(SAVE_OUT).join(file_name(file));
    let txt_dir = dir_of(game, Text::Save.txt(), file);
    let wk_dir = dir_of(game, Text::Save.wk(), file);
    let (has_txt, has_wk) = (has_dir(&txt_dir)?, has_dir(&wk_dir)?);
    let dir = match override_toml {
        None => {
            if !has_txt && !has_wk {
                return Ok((0, out, None));
            }
            workplace::wk_dir(&game.work, Text::Save, Path::new(&stem(file)), task)?
        }
        Some(_) => {
            if has_wk {
                wk_dir
            } else if has_txt {
                txt_dir
            } else {
                wk_dir
            }
        }
    };
    let mut s = Save::parse(&fsx::read(file)?)?;
    let n = s.import_with(&dir, override_toml)?;
    let bytes = if n > 0 {
        fsx::check_writable(&out)?;
        Some(s.build()?)
    } else {
        None
    };
    Ok((n, out, bytes))
}

/// 按 `save\wk\<存档名>\` 里改过的东西压回一个存档（wk 里没有的先从 txt 复制）；返回（改了几处, 写到哪）。
/// 两边都没导出过这个存档：没有改动。
pub fn import_one(game: &Game, file: &Path, task: &Task) -> Result<(usize, PathBuf)> {
    let (n, out, bytes) = plan_one(game, file, None, task)?;
    if let Some(bytes) = bytes {
        fsx::write(&out, &bytes)?;
    }
    Ok((n, out))
}

pub fn run(game: &Game, cmd: SavCmd, task: &Task) -> Result<()> {
    match cmd {
        SavCmd::Export { files, encoding } => {
            let read = vnab_kit::cli::read_encoding(&encoding)?;
            let cp = game.encoding(read)?;
            let list = saves(game, &files)?;
            task.stage(tr!("存档", "Saves"), list.len() as u64);
            let mut done = 0;
            for p in list {
                let name = file_name(&p);
                let r = task.each(&name, || Save::parse(&fsx::read(&p)?)?.export(&dir_of(game, Text::Save.txt(), &p), cp))?;
                done += usize::from(r.is_some());
                task.advance(1);
            }
            task.end(Line::ok(Cat::Export, super::qty(done, "存档", "saves")).to(&game.at(Text::Save.txt()), &super::bases(game)));
        }
        SavCmd::Import { files } => {
            let list = saves(game, &files)?;
            task.stage(tr!("存档", "Saves"), list.len() as u64);
            let mut ready = Vec::new();
            let mut failed = 0usize;
            for p in list {
                let name = file_name(&p);
                match task.each(&name, || plan_one(game, &p, None, task))? {
                    Some((n, out, bytes)) => {
                        if let Some(bytes) = bytes {
                            ready.push((name, n, out, bytes));
                        }
                    }
                    None => failed += 1,
                }
                task.advance(1);
            }
            super::out::stop_on_failures(failed, Cat::Import, task)?;
            let mut written = 0;
            for (name, n, out, bytes) in ready {
                fsx::write(&out, &bytes)?;
                task.put(Line::ok(Cat::Import, name).to(&out, &super::bases(game)).value(if vnab_core::i18n::zh() {
                    format!("修改 {} 处", count(n))
                } else {
                    items(n, "", "changes")
                }));
                written += 1;
            }
            task.end(Line::ok(Cat::Import, trf!("写回 {}", "wrote {}", super::qty(written, "存档", "saves"))));
        }
    }
    task.summary()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saves_are_where_the_engine_puts_them() {
        let t = crate::game::tests::make("sav");
        let g = Game::open(Some(t.0.clone()), None).unwrap();
        assert!(saves(&g, &[]).unwrap().is_empty());
        std::fs::create_dir_all(t.0.join("save")).unwrap();
        std::fs::write(t.0.join("save").join("a.SD"), b"").unwrap();
        assert_eq!(saves(&g, &[]).unwrap().len(), 1);
        let mut dat = vec![0u8; 128];
        std::fs::write(t.0.join("yssfs.dat"), &dat).unwrap();
        assert_eq!(saves(&g, &[]).unwrap().len(), 1);
        // 放在“我的文档”的、文件不对的：报错；写明的照写明的。
        dat[84] = 2;
        std::fs::write(t.0.join("yssfs.dat"), &dat).unwrap();
        assert!(saves(&g, &[]).is_err() && saves(&g, &[t.0.join("save")]).is_ok());
        std::fs::write(t.0.join("yssfs.dat"), &dat[..100]).unwrap();
        assert!(saves(&g, &[]).is_err());
        // 不同目录的同名存档会写到一起。
        std::fs::create_dir_all(t.0.join("b")).unwrap();
        std::fs::write(t.0.join("b").join("A.sd"), b"").unwrap();
        assert!(saves(&g, &[t.0.join("save"), t.0.join("b")]).is_err());
        // 不是存档的：记成失败。
        let task = Task::silent();
        std::fs::remove_file(t.0.join("yssfs.dat")).unwrap();
        assert!(run(&g, SavCmd::Export { files: Vec::new(), encoding: "auto".into() }, &task).is_err());
        drop(g);
    }
}
