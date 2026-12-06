//! `vnab cs pic`：HG 图片的修图流程（[`vnab_kit::pic`]）——导出 PNG 到 `pic\png`，`pic\fix_finish` 里修好的 PNG
//! 转回 HG 写到 `pic\new`，`pic\new` 里的图回封到 `archive\out`；以及立绘查看器。`<封包>`、`<成员>` 的写法见 [`crate::picwork`]。

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::Arc;

use anyhow::{Context, Result, bail};
use clap::Subcommand;
use rayon::prelude::*;

use vnab_core::log::{Cat, Line};
use vnab_core::workplace::{self, PIC_FIX_FINISH, PIC_PNG};
use vnab_kit::pic::{Job, Shape};

use super::ui;
use crate::game::{Change, Game, OpenInt, Target, ext_of, file_name};
use crate::picwork::{LOOSE, key_of};

#[derive(Subcommand)]
pub enum PicCmd {
    /// 导出 PNG 到 <工作目录>\pic\png\<封包>\：单帧图是 <成员>.png，多帧图是 <成员>\ 目录（每帧一张 + frames.toml）；同时建好 pic 下的 fix_pre、fix_do、fix_finish、new
    Export {
        /// 封包名、成员名、文件或目录，可多个；默认游戏全部封包里的 HG 图片
        input: Vec<String>,
    },
    /// 转回引擎格式：<工作目录>\pic\fix_finish 里修好的 PNG（名字和 pic\png 里的一样）按原图无损编码回 HG，写到 pic\new；不匹配任何成员的报错，一张都不写
    Convert {
        /// 只转这些：封包名或 封包/成员，可多个；默认 fix_finish 里的全部
        #[arg(value_name = "封包/成员")]
        only: Vec<String>,
    },
    /// 回封：用 <工作目录>\pic\new 里的图替换原图，回封到 <工作目录>\archive\out\（和原图一样的不算改动）
    Import {
        /// 只回封这些：封包名或 封包/成员，可多个；默认 pic\new 里的全部
        #[arg(value_name = "封包/成员")]
        only: Vec<String>,
    },
    /// 图库：列出立绘 / CG；--render 全部导出到 <工作目录>\gallery\{sprite,cg,other}\
    Gallery {
        /// 把每张图写成 PNG
        #[arg(long)]
        render: bool,
    },
    /// 立绘查看器（图形界面）；pic\new 里有汉化图时显示它
    Viewer {
        /// 只看原图（不用 pic\new 里的汉化图）
        #[arg(long)]
        orig: bool,
    },
}

pub const EXTS: &[&str] = &["hg3", "hg2", "png"];

pub fn run(game: &mut Game, cmd: PicCmd) -> Result<()> {
    match cmd {
        PicCmd::Export { input } => export(game, &input),
        PicCmd::Convert { only } => convert(game, &only),
        PicCmd::Import { only } => import(game, &only),
        PicCmd::Gallery { render } => {
            let v = crate::viewer::CsGallery::new(crate::viewer::load(game.root()?, &game.task)?, game.work.clone());
            let [w, r] = game.bases();
            vnab_kit::gallery::run(&v, &game.work, &[&w, &r], render, |_| usize::MAX, &game.task)
        }
        PicCmd::Viewer { orig } => vnab_kit::cli::viewer(game.root()?, Some(&game.work), orig, &game.task),
    }
}

/// 成员名去掉目录。
fn base(member: &str) -> &str {
    member.rsplit(['/', '\\']).next().unwrap_or(member)
}

fn export(game: &mut Game, input: &[String]) -> Result<()> {
    let task = game.task.clone();
    let work = game.work.clone();
    let out = game.at(PIC_PNG);
    let targets = game.targets(input, EXTS)?;
    workplace::make_pic_dirs(&work)?;
    task.stage(&file_name(&out), targets.len() as u64);
    let done: Vec<bool> = targets
        .par_iter()
        .map(|t| {
            ui::item(&task, t.label(), || -> Result<()> {
                let bytes = t.read()?;
                let (archive, member) = key_of(t);
                let png = workplace::pic_png(&work, &archive, &member)?;
                if ext_of(&member) == "png" {
                    crate::hg::png_decode(&bytes)?;
                    return crate::fsx::write(&png, &bytes);
                }
                let image = crate::hg::Image::parse(&bytes)?;
                crate::hg::export_dir(&image, base(&member), png.parent().unwrap_or(&out))
            })
            .map(|r| r.is_some())
        })
        .collect::<Result<_, _>>()?;
    let n = done.iter().filter(|&&d| d).count();
    let [w, r] = game.bases();
    task.end(Line::ok(Cat::Export, tr!("图片", "Pictures")).to(&out, &[&w, &r]).value(crate::many(n, "张图", "images")));
    task.total(Line::ok(Cat::Export, crate::many(n, "张图", "images")));
    task.summary()
}

/// `only`（封包名或 `封包/成员`）里有没有这一项；空 = 全要。
fn wanted(only: &[String], archive: &str, member: &str) -> bool {
    let norm = |s: &str| s.replace('\\', "/").to_lowercase();
    let (a, m) = (norm(archive), norm(&format!("{archive}/{member}")));
    only.is_empty() || only.iter().any(|o| norm(o) == a || norm(o) == m)
}

/// 一个“封包”（游戏目录里的 .int，或 [`LOOSE`]）。
enum Source {
    Int(Arc<OpenInt>),
    Loose,
}

/// pic 目录里的封包名对应的游戏封包；游戏里没有就是 None。
fn source_of(game: &mut Game, archive: &str) -> Result<Option<Source>> {
    if archive.eq_ignore_ascii_case(LOOSE) {
        return Ok(Some(Source::Loose));
    }
    let known = game.archives()?.iter().map(|p| file_name(p)).find(|n| n.eq_ignore_ascii_case(archive));
    known.map(|n| game.open(&n).map(Source::Int)).transpose()
}

/// 按成员名找（`/` 和 `\` 一样、不分大小写）。
fn find(int: &OpenInt, member: &str) -> Option<usize> {
    let norm = |s: &str| s.replace('\\', "/");
    let want = norm(member);
    int.archive.entries.iter().position(|e| norm(&e.name).eq_ignore_ascii_case(&want))
}

/// 一个成员的原文件（游戏里的）。
fn original(root: &Path, src: &Source, member: &str) -> Result<(Target, Vec<u8>)> {
    let t = match src {
        Source::Int(int) => {
            let index = find(int, member).with_context(|| trf!("{} 里没有 {member}", "{} has no member {member}", int.name()))?;
            Target::Member { int: int.clone(), index }
        }
        Source::Loose => {
            let p = workplace::join_member(root, member)?;
            anyhow::ensure!(p.is_file(), "{}", trf!("游戏目录里没有 {member}", "the game folder has no {member}"));
            Target::loose(&p, root)
        }
    };
    let bytes = t.read()?;
    Ok((t, bytes))
}

/// fix_finish 里一个封包目录下的文件可能是哪些成员：`<成员>.png`、`<成员>.meta.toml` 的成员名、每一层目录名（原样的大小写）。
fn candidates(dir: &Path) -> Result<Vec<String>> {
    let mut out: Vec<String> = Vec::new();
    let mut seen = HashSet::new();
    for f in workplace::files_under(dir)? {
        let rel = f.to_string_lossy().replace('\\', "/");
        let mut names = Vec::new();
        const META_SUFFIX: &str = ".meta.toml";
        if rel.len() > META_SUFFIX.len() && rel.as_bytes()[rel.len() - META_SUFFIX.len()..].eq_ignore_ascii_case(META_SUFFIX.as_bytes()) {
            names.push(rel[..rel.len() - META_SUFFIX.len()].to_owned());
        } else if let Some((stem, ext)) = rel.rsplit_once('.')
            && ext.eq_ignore_ascii_case("png")
        {
            names.push(stem.to_owned());
        }
        let mut at = rel.as_str();
        while let Some((parent, _)) = at.rsplit_once('/') {
            names.push(parent.to_owned());
            at = parent;
        }
        for n in names {
            if seen.insert(n.to_lowercase()) {
                out.push(n);
            }
        }
    }
    Ok(out)
}

/// 这个封包里 fix_finish 用得到的图成员和它们的样子（多帧图或单帧图带 `<成员>\frames.toml` 子目录时是目录）。只解析可能用到的成员，不整个封包读。
fn members_for(root: &Path, src: &Source, dir: &Path) -> Result<Vec<(String, Shape)>> {
    let mut out = Vec::new();
    for cand in candidates(dir)? {
        let ext = ext_of(&cand);
        if !EXTS.contains(&ext.as_str()) {
            continue;
        }
        let name = cand.replace('/', "\\");
        let found = match src {
            Source::Int(int) => find(int, &name).map(|i| int.archive.entries[i].name.clone()),
            Source::Loose => workplace::join_member(root, &cand)?.is_file().then(|| name.clone()),
        };
        let Some(member) = found else { continue };
        if ext == "png" {
            out.push((member, Shape::Single));
            continue;
        }
        let (_, bytes) = original(root, src, &member)?;
        let image = crate::hg::Image::parse(&bytes).with_context(|| member.clone())?;
        let has_folder = workplace::join_member(dir, &cand)?.is_dir();
        out.push((member, if image.frames.len() > 1 || has_folder { Shape::Folder } else { Shape::Single }));
    }
    Ok(out)
}

fn convert(game: &mut Game, only: &[String]) -> Result<()> {
    let task = game.task.clone();
    let work = game.work.clone();
    let root = game.root()?.to_path_buf();
    let fin = PIC_FIX_FINISH.under(&work);
    // 先把 fix_finish 下各封包目录对应的封包和成员找好，再交给公共的归类（不匹配任何成员的报错）。
    let mut sources: HashMap<String, Source> = HashMap::new();
    let mut known: HashMap<String, Vec<(String, Shape)>> = HashMap::new();
    for dir in std::fs::read_dir(&fin).into_iter().flatten() {
        let dir = dir.with_context(|| fin.display().to_string())?.path();
        if !dir.is_dir() {
            continue;
        }
        let archive = file_name(&dir);
        if let Some(src) = source_of(game, &archive)? {
            known.insert(archive.to_lowercase(), members_for(&root, &src, &dir)?);
            sources.insert(archive.to_lowercase(), src);
        }
    }
    let all_jobs = vnab_kit::pic::finished(&work, &[], |a| Ok(known.get(&a.to_lowercase()).cloned()))?;
    if !only.is_empty() {
        let missing: Vec<&str> =
            only.iter().filter(|o| !all_jobs.iter().any(|j| wanted(std::slice::from_ref(*o), &j.archive, &j.member))).map(String::as_str).collect();
        if !missing.is_empty() {
            bail!("{}", trf!("{} 里没有 {} 的图", "{} has no pictures of {}", PIC_FIX_FINISH.rel(), missing.join(", ")));
        }
    }
    let jobs: Vec<Job> = all_jobs.into_iter().filter(|j| wanted(only, &j.archive, &j.member)).collect();
    if jobs.is_empty() {
        bail!("{}", trf!("{} 里没有 {} 的图", "{} has no pictures of {}", PIC_FIX_FINISH.rel(), only.join(", ")));
    }
    vnab_kit::pic::convert(
        &work,
        &jobs,
        |j| {
            let src = sources.get(&j.archive.to_lowercase()).context(j.archive.clone())?;
            let (_, orig) = original(&root, src, &j.member)?;
            let new = if ext_of(&j.member) == "png" {
                let bytes = crate::fsx::read(&j.path)?;
                crate::hg::png_decode(&bytes)?;
                bytes
            } else {
                let dir = j.path.parent().unwrap_or(&fin);
                crate::hg::import_dir(&orig, base(&j.member), dir)?
            };
            let same = new == orig;
            Ok((new, same))
        },
        &task,
    )?;
    task.summary()
}

fn import(game: &mut Game, only: &[String]) -> Result<()> {
    let task = game.task.clone();
    let work = game.work.clone();
    let root = game.root()?.to_path_buf();
    let new = vnab_kit::pic::new_files(&work)?;
    if new.is_empty() {
        bail!("{}", vnab_kit::pic::nothing_new());
    }
    if !only.is_empty() {
        let missing: Vec<&str> = only
            .iter()
            .filter(|o| !new.iter().any(|(a, files)| files.iter().any(|(m, _)| wanted(std::slice::from_ref(*o), a, m))))
            .map(String::as_str)
            .collect();
        if !missing.is_empty() {
            bail!("{}", trf!("{} 里没有 {} 的图", "{} has no pictures of {}", workplace::PIC_NEW.rel(), missing.join(", ")));
        }
    }
    let mut edits: Vec<Change> = Vec::new();
    let mut seen = 0;
    for (archive, files) in &new {
        let files: Vec<&(String, std::path::PathBuf)> = files.iter().filter(|(m, _)| wanted(only, archive, m)).collect();
        if files.is_empty() {
            continue;
        }
        let Some(src) = source_of(game, archive)? else {
            task.item_failed(archive, &anyhow::anyhow!("{}", tr!("游戏里没有这个封包", "the game has no such archive")))?;
            continue;
        };
        for (member, path) in files {
            seen += 1;
            let r = task.each(format!("{archive}/{member}"), || -> Result<Option<Change>> {
                let (t, orig) = original(&root, &src, member)?;
                let data = crate::fsx::read(path)?;
                Ok((data != orig).then_some((t, data)))
            })?;
            edits.extend(r.flatten());
        }
    }
    if seen == 0 {
        bail!("{}", trf!("{} 里没有 {} 的图", "{} has no pictures of {}", workplace::PIC_NEW.rel(), only.join(", ")));
    }
    ui::stop_on_failures(&task, Cat::Import)?;
    if edits.is_empty() {
        task.info(Cat::Skip, tr!("pic\\new 里的图都和原图一样，不回封", "The pictures in pic\\new are all identical to the originals; nothing packed"));
        return Ok(());
    }
    ui::pack(game, edits)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::int::{Archive, Layout};
    use vnab_core::workplace::{ARCHIVE_OUT, PIC_NEW};

    /// 一个游戏：image.int 里一张单帧图、一张三帧图。
    fn game(name: &str) -> (crate::samples::TempDir, Game, Vec<u8>, Vec<u8>) {
        let tmp = crate::samples::temp_dir(name);
        let root = tmp.0.join("game");
        std::fs::create_dir_all(root.join("config")).unwrap();
        std::fs::write(root.join("a.exe"), b"x").unwrap();
        std::fs::write(
            root.join("config").join("startup.xml"),
            "<INT><int00><name>image</name><int>image.int</int><ext>hg3</ext><dir>image</dir></int00></INT>",
        )
        .unwrap();
        let one = crate::hg::tests::synth(crate::hg::Version::Hg3(0x300), &[(4, 4)]).0;
        let three = crate::hg::tests::synth(crate::hg::Version::Hg3(0x300), &[(4, 4), (3, 2), (2, 2)]).0;
        let m = vec![("one.hg3".to_owned(), one.clone()), ("ev\\three.hg3".to_owned(), three.clone()), ("x.txt".to_owned(), b"t".to_vec())];
        std::fs::write(root.join("image.int"), Archive::build(&m, Layout::Plain, None).unwrap()).unwrap();
        let g = Game::new(Some(root), Some(tmp.0.join("work")), &vnab_core::Task::silent()).unwrap();
        (tmp, g, one, three)
    }

    fn fresh(g: &Game) -> Game {
        Game::new(g.root.clone(), Some(g.work.clone()), &vnab_core::Task::silent()).unwrap()
    }

    /// 导出到 pic\png；fix_finish → new 按原格式转回（不匹配任何成员的报错，new 不动）；new → archive\out。
    #[test]
    fn png_fix_finish_new_out() {
        let (tmp, mut g, one, three) = game("pic");
        let work = tmp.0.join("work");
        export(&mut g, &[]).unwrap();
        let png = PIC_PNG.under(&work).join("image.int");
        assert!(png.join("one.hg3.png").is_file() && png.join("ev").join("three.hg3").join("frames.toml").is_file());
        assert!(PIC_FIX_FINISH.under(&work).is_dir() && workplace::PIC_FIX_DO.under(&work).is_dir());
        // fix_finish 是空的：报错。
        assert!(convert(&mut fresh(&g), &[]).is_err());
        assert!(import(&mut fresh(&g), &[]).is_err(), "pic\\new 是空的");
        // 改一张单帧图，多帧图原样放进去。
        let fin = PIC_FIX_FINISH.under(&work).join("image.int");
        let px = crate::hg::png_encode(&[9u8; 4 * 4 * 4], 4, 4).unwrap();
        crate::fsx::write(&fin.join("one.hg3.png"), &px).unwrap();
        for f in workplace::files_under(&png.join("ev").join("three.hg3")).unwrap() {
            crate::fsx::write(&fin.join("ev").join("three.hg3").join(&f), &std::fs::read(png.join("ev").join("three.hg3").join(&f)).unwrap()).unwrap();
        }
        // 不匹配任何成员：报错，new 不动。
        crate::fsx::write(&fin.join("typo.hg3.png"), &px).unwrap();
        crate::fsx::write(&PIC_FIX_FINISH.under(&work).join("zz.int").join("a.hg3.png"), &px).unwrap();
        let e = format!("{:#}", convert(&mut fresh(&g), &[]).unwrap_err());
        assert!(e.contains("typo.hg3.png") && e.contains("zz.int"), "{e}");
        assert!(vnab_kit::pic::new_files(&work).unwrap().is_empty());
        std::fs::remove_file(fin.join("typo.hg3.png")).unwrap();
        std::fs::remove_dir_all(PIC_FIX_FINISH.under(&work).join("zz.int")).unwrap();
        convert(&mut fresh(&g), &[]).unwrap();
        let new = PIC_NEW.under(&work).join("image.int");
        assert_eq!(std::fs::read(new.join("ev").join("three.hg3")).unwrap(), three, "原样放回的逐字节相同");
        let changed = std::fs::read(new.join("one.hg3")).unwrap();
        assert_ne!(changed, one);
        assert_eq!(crate::hg::Image::parse(&changed).unwrap().decode(0).unwrap(), vec![9u8; 4 * 4 * 4]);
        // 回封：只换改了的。
        import(&mut fresh(&g), &[]).unwrap();
        let out = OpenInt::load(&ARCHIVE_OUT.under(&work).join("image.int"), None).unwrap();
        assert_eq!(out.read(out.find("one.hg3").unwrap()).unwrap(), changed);
        assert_eq!(out.read(out.find("ev\\three.hg3").unwrap()).unwrap(), three);
        // pic\new 里不是成员的：报错。
        crate::fsx::write(&new.join("nope.hg3"), b"?").unwrap();
        assert!(import(&mut fresh(&g), &[]).is_err());
    }

    /// .png 成员走 pic export / convert / import；单帧 HG 可经 <成员>\frames.toml 目录增帧转换。
    #[test]
    fn png_member_and_single_hg_folder_convert() {
        let tmp = crate::samples::temp_dir("pic-png-ext");
        let root = tmp.0.join("game");
        let work = tmp.0.join("work");
        std::fs::create_dir_all(root.join("config")).unwrap();
        std::fs::write(root.join("a.exe"), b"x").unwrap();
        std::fs::write(
            root.join("config").join("startup.xml"),
            "<INT><int00><name>image</name><int>image.int</int><ext>hg3</ext><dir>image</dir></int00></INT>",
        )
        .unwrap();
        let one = crate::hg::tests::synth(crate::hg::Version::Hg3(0x300), &[(4, 4)]).0;
        let orig_png = crate::hg::png_encode(&[10u8; 2 * 2 * 4], 2, 2).unwrap();
        let m = vec![("one.hg3".to_owned(), one.clone()), ("ui.png".to_owned(), orig_png.clone())];
        std::fs::write(root.join("image.int"), Archive::build(&m, Layout::Plain, None).unwrap()).unwrap();
        let mut g = Game::new(Some(root), Some(work.clone()), &vnab_core::Task::silent()).unwrap();
        export(&mut g, &[]).unwrap();
        let png_dir = PIC_PNG.under(&work).join("image.int");
        assert_eq!(std::fs::read(png_dir.join("ui.png.png")).unwrap(), orig_png);
        assert!(png_dir.join("one.hg3.meta.toml").is_file());

        // 替换 ui.png，并把单帧 one.hg3 用 frames.toml 目录扩成两帧。
        let fin = PIC_FIX_FINISH.under(&work).join("image.int");
        let new_png = crate::hg::png_encode(&[220u8; 2 * 2 * 4], 2, 2).unwrap();
        crate::fsx::write(&fin.join("ui.png.png"), &new_png).unwrap();
        let sub = fin.join("one.hg3");
        crate::hg::export_frames(&crate::hg::Image::parse(&one).unwrap(), "one.hg3", &sub).unwrap();
        let extra = crate::hg::png_encode(&[55u8; 3 * 3 * 4], 3, 3).unwrap();
        crate::fsx::write(&sub.join("add.png"), &extra).unwrap();
        let mut t = std::fs::read_to_string(sub.join("frames.toml")).unwrap();
        t.push_str("\n[[frame]]\npng = \"add.png\"\nid = 5\noffset = [0, 0]\ncanvas = [8, 8]\norigin = [0, 0]\ntransparent = false\n");
        crate::fsx::write(&sub.join("frames.toml"), t.as_bytes()).unwrap();

        convert(&mut fresh(&g), &[]).unwrap();
        import(&mut fresh(&g), &[]).unwrap();
        let out = OpenInt::load(&ARCHIVE_OUT.under(&work).join("image.int"), None).unwrap();
        assert_eq!(out.read(out.find("ui.png").unwrap()).unwrap(), new_png);
        let rebuilt_hg = crate::hg::Image::parse(&out.read(out.find("one.hg3").unwrap()).unwrap()).unwrap();
        assert_eq!(rebuilt_hg.frames.len(), 2);
    }
}
