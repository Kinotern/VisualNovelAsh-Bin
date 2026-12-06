//! `vnab cs msg`：CST 剧本的翻译文本（◇◆ 双行格式）导出与回注。一个剧本一个文本。

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use clap::Subcommand;
use rayon::prelude::*;

use crate::cst::Scene;

use vnab_core::log::{Cat, Line, count};
use vnab_core::workplace::{self, Text};

use super::ui;
use crate::game::{Game, Target, ext_of, file_name};

#[derive(Subcommand)]
pub enum MsgCmd {
    /// 导出 ◇◆ 双行文本：每个剧本一个文件，写到 <工作目录>\msg\txt\<剧本>.txt（覆盖；几个封包里同名的剧本放进 msg\txt\<封包>\）；没有可翻译文字的剧本不出文件
    Export {
        /// 封包名、成员名、文件或目录，可多个；默认游戏全部封包里的 .cst
        input: Vec<String>,
        /// 剧本的读取编码：auto 是逐个试 cp932、gbk、utf-8，用游戏自己的数据核对，或任意编码的名字、WHATWG 标签、Windows 代码页号
        #[arg(long, value_name = "编码", default_value = "auto")]
        encoding: String,
    },
    /// 回注：读 <工作目录>\msg\wk 里的 ◆ 行（没有的先从 msg\txt 复制）写回剧本，回封到 <工作目录>\archive\out（有一处不匹配就整个不写）
    Import {
        /// 封包名、成员名、文件或目录，可多个；默认游戏全部封包里的 .cst
        input: Vec<String>,
        /// 写回编码（任意编码的名字、WHATWG 标签或 Windows 代码页号），默认和读取编码相同；汉化版通常配合改过的 exe 用 gbk，这时回注的剧本都按它重新编码
        #[arg(long, value_name = "编码")]
        encoding: Option<String>,
        /// 剧本的读取编码（同 export），auto 是逐个试 cp932、gbk、utf-8，用游戏自己的数据核对
        #[arg(long, value_name = "编码", default_value = "auto")]
        read_encoding: String,
    },
}

pub fn run(game: &mut Game, cmd: MsgCmd) -> Result<()> {
    match cmd {
        MsgCmd::Export { input, encoding } => export(game, &input, vnab_kit::cli::read_encoding(&encoding)?),
        MsgCmd::Import { input, encoding, read_encoding: read } => import(game, &input, encoding.as_deref(), vnab_kit::cli::read_encoding(&read)?),
    }
}

/// 剧本与解析结果。读不出、解不开的记成失败（回注时有失败就不写）。
/// 读剧本；`read` 是读取编码（None = `auto`，每个剧本按自己的字符串试，见 [`crate::text::Read`]）。
fn load(game: &mut Game, input: &[String], read: Option<crate::text::Codepage>) -> Result<Vec<(Target, Scene)>> {
    let task = game.task.clone();
    let targets = game.targets(input, &["cst"])?;
    let root = game.root.clone();
    let read = crate::text::Read::of(read, root.as_deref());
    let parsed: Vec<Option<(Target, Scene)>> =
        targets.par_iter().map(|t| task.each(t.label(), || Ok((t.clone(), Scene::parse_read(&t.read()?, read)?)))).collect::<Result<_, _>>()?;
    Ok(parsed.into_iter().flatten().collect())
}

fn stem(name: &str) -> String {
    name.rsplit_once('.').map_or(name, |(s, _)| s).to_owned()
}

/// 封包名去掉 `.int`（散文件是 `loose`）：同名剧本分开放时的子目录名。
fn group_dir(t: &Target) -> String {
    stem(&t.group())
}

/// 不止一个封包（或散文件与封包）里都有的剧本名（不带扩展名、不分大小写）。这些剧本的文本放进 `msg\txt\<封包>\`，
/// 免得互相覆盖；其余的直接放在 `msg\txt\` 下面（wk 里同样）。游戏里的全部封包都算上，所以只导出一部分时位置也不变。
fn shared_names(game: &mut Game, targets: &[Target]) -> Result<HashSet<String>> {
    let mut groups: HashMap<String, HashSet<String>> = HashMap::new();
    for t in targets {
        groups.entry(stem(&t.name()).to_lowercase()).or_default().insert(group_dir(t).to_lowercase());
    }
    if game.root.is_some() {
        for int in game.open_all()? {
            let g = stem(&int.name()).to_lowercase();
            for e in int.archive.entries.iter().filter(|e| ext_of(&e.name) == "cst") {
                groups.entry(stem(&e.name).to_lowercase()).or_default().insert(g.clone());
            }
        }
    }
    Ok(groups.into_iter().filter(|(_, g)| g.len() > 1).map(|(n, _)| n).collect())
}

/// 剧本 `t` 的翻译文本放在哪里：`<dir>\<剧本>.txt`，同名剧本在几个封包里都有时 `<dir>\<封包>\<剧本>.txt`。
fn txt_path(dir: &Path, shared: &HashSet<String>, t: &Target) -> PathBuf {
    let name = stem(&t.name());
    let file = format!("{name}.txt");
    if shared.contains(&name.to_lowercase()) { dir.join(group_dir(t)).join(file) } else { dir.join(file) }
}

fn export(game: &mut Game, input: &[String], read: Option<crate::text::Codepage>) -> Result<()> {
    let task = game.task.clone();
    let scenes = load(game, input, read)?;
    let dir = game.at(Text::Msg.txt());
    let targets: Vec<Target> = scenes.iter().map(|s| s.0.clone()).collect();
    let shared = shared_names(game, &targets)?;
    // 没有可翻译文字的剧本（只有命令、只有空白）不写文件。
    let (mut n, mut entries, mut stale, mut bad) = (0, 0, Vec::new(), Vec::new());
    let review = vnab_kit::pairs::Review::default();
    for (t, scene) in &scenes {
        let file = txt_path(&dir, &shared, t);
        let Some(text) = task.each(t.label(), || crate::cst::export_text(scene))? else { continue };
        if text.is_empty() {
            // 以前导出过、现在没有可翻译内容的文件：不删（可能写了东西），提醒一下。
            if file.is_file() {
                let [w, r] = game.bases();
                stale.push(vnab_core::log::path(&file, &[&w, &r]));
            }
            continue;
        }
        bad.extend(ui::Undecodable::of(t.label(), scene.codepage, scene.undecodable_all()));
        crate::fsx::write(&file, text.as_bytes())?;
        review.check(&file_name(&file), &text);
        n += 1;
        entries += text.lines().filter(|l| l.starts_with('◇')).count();
    }
    let [w, r] = game.bases();
    task.put(Line::ok(Cat::Export, crate::many(n, "剧本", "scenes")).to(&dir, &[&w, &r]).value(crate::many(entries, "条", "entries")));
    task.total(Line::ok(Cat::Export, format!("{} · {}", crate::many(n, "剧本", "scenes"), crate::many(entries, "条", "entries"))));
    review.report(&task);
    ui::report_undecodable(&task, &bad);
    if !stale.is_empty() {
        stale.sort();
        task.warn_list(
            Cat::Note,
            tr!(
                format!("{} 个已导出的文件对应的剧本目前没有可翻译的内容，已保留，回注前请手动删除", count(stale.len())),
                format!(
                    "{} {} {} to scenes with no translatable content; kept as is, remove them before importing",
                    count(stale.len()),
                    vnab_core::log::noun(stale.len(), "exported files"),
                    vnab_core::log::verb(stale.len(), "belongs", "belong")
                )
            ),
            &stale,
        );
    }
    task.summary()
}

/// 回注读工作稿 msg\wk：整个游戏时 txt 里有、wk 里没有的先复制过去，wk 里有几个算几个，不匹配任何剧本的报错；
/// 点名的剧本每个都要有译文（wk 里没有就从 txt 复制，两边都没有报错）；点名封包 / 目录时跳过不含可翻译条目的纯命令剧本。
fn import(game: &mut Game, input: &[String], encoding: Option<&str>, read: Option<crate::text::Codepage>) -> Result<()> {
    let task = game.task.clone();
    let codepage = encoding.map(crate::text::Codepage::parse).transpose()?;
    let work = game.work.clone();
    let whole = input.is_empty();
    let path = if whole { workplace::wk_dir(&work, Text::Msg, Path::new(""), &task)? } else { Text::Msg.wk().under(&work) };
    let mut scenes = load(game, input, read)?;
    // 剧本 → 译文文件：按 export 的位置。
    let targets: Vec<Target> = scenes.iter().map(|s| s.0.clone()).collect();
    let shared = shared_names(game, &targets)?;
    let files: Vec<PathBuf> = targets.iter().map(|t| txt_path(&path, &shared, t)).collect();
    if whole {
        ui::no_leftovers(&path, &files, &[])?;
    } else {
        for ((t, scene), f) in scenes.iter().zip(&files) {
            if !f.is_file() {
                let empty = task.each(t.label(), || Ok(crate::cst::export_text(scene)?.is_empty()))?;
                if empty == Some(true) {
                    continue;
                }
            }
            workplace::wk_file(&work, Text::Msg, f.strip_prefix(&path)?, &task)?;
        }
    }
    let (mut changed, mut edits) = (0, Vec::new());
    for ((t, scene), file) in scenes.iter_mut().zip(&files) {
        task.check()?;
        let done = task.each(t.label(), || -> Result<Option<(usize, Vec<u8>)>> {
            if !file.is_file() {
                return Ok(None);
            }
            let before = t.read()?;
            let report = crate::cst::import_text(scene, &crate::fsx::read_text(file)?).with_context(|| file.display().to_string())?;
            if let Some(cp) = codepage {
                scene.recode(cp)?;
            }
            let new = scene.build().with_context(|| trf!("剧本 {} 写不回去", "Scene {} cannot be written back", t.label()))?;
            Ok((new != before).then_some((report.changed, new)))
        })?;
        if let Some(Some((n, new))) = done {
            changed += n;
            edits.push((t.clone(), new));
        }
    }
    ui::stop_on_failures(&task, Cat::Import)?;
    if edits.is_empty() {
        task.info(Cat::Skip, tr!("译文没有改动，不回封", "The translation has no changes; nothing packed"));
        return Ok(());
    }
    task.put(Line::ok(Cat::Import, crate::many(edits.len(), "剧本", "scenes")).value(trf!("写回 {}", "{} updated", crate::many(changed, "条", "entries"))));
    ui::pack(game, edits)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cst::Record;
    use crate::int::{Archive, Layout};
    use crate::text::Codepage;
    use vnab_core::workplace::ARCHIVE_OUT;

    fn scene(text: &str) -> Vec<u8> {
        Scene::new(vec![Record::Message(text.into()), Record::Input], Codepage::Cp932).build().unwrap()
    }

    fn game(name: &str) -> (crate::samples::TempDir, Game) {
        let tmp = crate::samples::temp_dir(name);
        let root = tmp.0.join("game");
        std::fs::create_dir_all(root.join("config")).unwrap();
        std::fs::write(root.join("a.exe"), b"x").unwrap();
        std::fs::write(
            root.join("config").join("startup.xml"),
            "<INT><int00><name>scene</name><int>scene.int</int><ext>cst</ext><dir>scene</dir></int00></INT>",
        )
        .unwrap();
        let pack =
            |m: &[(&str, Vec<u8>)]| Archive::build(&m.iter().map(|(n, d)| ((*n).to_owned(), d.clone())).collect::<Vec<_>>(), Layout::Plain, None).unwrap();
        std::fs::write(root.join("scene.int"), pack(&[("a.cst", scene("ああ")), ("b.cst", scene("いい")), ("bad.cst", b"CatSceneXX".to_vec())])).unwrap();
        std::fs::write(root.join("other.int"), pack(&[("a.cst", scene("うう"))])).unwrap();
        let g = Game::new(Some(root), Some(tmp.0.join("work")), &vnab_core::Task::silent()).unwrap();
        (tmp, g)
    }

    /// 坏剧本让命令失败、回注什么都不写；译文按位置对应（msg\wk，没有的从 msg\txt 复制），不匹配的文件报错。
    #[test]
    fn import_matches_by_location_or_fails() {
        let (tmp, mut g) = game("msg");
        let cp = Some(crate::text::Codepage::Cp932);
        let work = tmp.0.join("work");
        let fresh = |g: &Game| Game::new(g.root.clone(), Some(g.work.clone()), &vnab_core::Task::silent()).unwrap();
        assert!(import(&mut fresh(&g), &[], None, cp).is_err(), "txt、wk 都没有");
        assert!(export(&mut g, &[], cp).is_err(), "有解不开的剧本");
        let txt = Text::Msg.txt().under(&work);
        let wk = Text::Msg.wk().under(&work);
        assert!(txt.join("scene").join("a.txt").is_file() && txt.join("b.txt").is_file());
        // 翻译改的是 wk 里的。
        let a2 = txt.join("other").join("a.txt");
        let edited = std::fs::read_to_string(&a2).unwrap().replace("◆うう", "◆ええ");
        crate::fsx::write(&wk.join("other").join("a.txt"), edited.as_bytes()).unwrap();
        let out = ARCHIVE_OUT.under(&work);
        assert!(import(&mut fresh(&g), &[], None, cp).is_err());
        assert!(!out.exists(), "有失败就不写");
        assert!(wk.join("b.txt").is_file(), "wk 里没有的从 txt 复制过来");
        assert_eq!(std::fs::read_to_string(wk.join("other").join("a.txt")).unwrap(), edited, "wk 里已有的不覆盖");
        // 点名好的：只写改了的那个封包。
        let good: Vec<String> = ["scene.int/a.cst", "scene.int/b.cst", "other.int/a.cst"].map(str::to_owned).to_vec();
        import(&mut fresh(&g), &good, None, cp).unwrap();
        assert!(out.join("other.int").is_file() && !out.join("scene.int").exists());
        // 放错位置的文件：整个游戏回注时报错。
        std::fs::write(wk.join("a.txt"), "x").unwrap();
        let e = format!("{:#}", import(&mut fresh(&g), &[], None, cp).unwrap_err());
        assert!(e.contains("a.txt"), "{e}");
        // ◆ 行不匹配：报错。
        std::fs::write(wk.join("b.txt"), "◇00000000◇msg◇别的\n◆00000000◆msg◆译文\n").unwrap();
        assert!(import(&mut fresh(&g), &["scene.int/b.cst".to_owned()], None, cp).is_err());
    }

    /// `msg import <archive>` 跳过不含可翻译条目的纯命令 `.cst`。
    #[test]
    fn import_archive_skips_command_only_scene() {
        let tmp = crate::samples::temp_dir("msg-cmd-only");
        let root = tmp.0.join("game");
        let work = tmp.0.join("work");
        std::fs::create_dir_all(root.join("config")).unwrap();
        std::fs::write(root.join("a.exe"), b"x").unwrap();
        std::fs::write(
            root.join("config").join("startup.xml"),
            "<INT><int00><name>scene</name><int>scene.int</int><ext>cst</ext><dir>scene</dir></int00></INT>",
        )
        .unwrap();
        let cmd_only = Scene::new(vec![Record::Command("bgm play 01".into())], Codepage::Cp932).build().unwrap();
        let pack = Archive::build(&[("a.cst".into(), scene("ああ")), ("cmd.cst".into(), cmd_only)], Layout::Plain, None).unwrap();
        std::fs::write(root.join("scene.int"), pack).unwrap();
        let cp = Some(Codepage::Cp932);
        let fresh = || Game::new(Some(root.clone()), Some(work.clone()), &vnab_core::Task::silent()).unwrap();
        export(&mut fresh(), &["scene.int".into()], cp).unwrap();
        assert!(!Text::Msg.txt().under(&work).join("cmd.txt").exists());
        let txt = Text::Msg.txt().under(&work).join("a.txt");
        crate::fsx::write(&Text::Msg.wk().under(&work).join("a.txt"), std::fs::read_to_string(&txt).unwrap().replace("◆ああ", "◆いい").as_bytes()).unwrap();
        import(&mut fresh(), &["scene.int".into()], None, cp).unwrap();
        assert!(ARCHIVE_OUT.under(&work).join("scene.int").is_file());
    }
}
