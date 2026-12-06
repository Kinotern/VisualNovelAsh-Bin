//! `vnab params pic …`：图片导出、转换、回封、合成与查看器。

use std::path::{Path, PathBuf};

use anyhow::{Result, bail};
use clap::Subcommand;
use vnab_core::Task;
use vnab_core::workplace::{self, ARCHIVE_OUT, PIC_FIX_FINISH, PIC_PNG};

use super::game::{GameCtx, archives};
use crate::pic::png::Level;
use crate::pic::work;
use vnab_core::log::{Cat, Line, count, ratio};

#[derive(Subcommand)]
pub enum PicCmd {
    /// 从游戏封包导出图片（看成员的文件头），转成 PNG 写到 pic\png\<封包>\<成员>.png（动画是 <成员>\ 目录，每帧一张）
    Export {
        /// 只导出这些封包（游戏目录里的名字，或带目录的路径），默认全部
        arcs: Vec<String>,
        /// PNG 压缩：fast（快，默认）或 best（文件小）
        #[arg(long, default_value = "fast", value_name = "级别")]
        level: String,
        /// 只导出这些成员（条目名，如 bg01a.bmp，可多个；不分大小写，可不带扩展名）；要和单个封包一起用
        #[arg(long, value_name = "名字", num_args = 1..)]
        only: Vec<String>,
    },
    /// 转回引擎格式：pic\fix_finish 里修好的 PNG 按原成员的格式写到 pic\new（不匹配任何成员的报错）
    Convert {
        /// 只转这些封包，默认 pic\fix_finish 里有图的全部
        arcs: Vec<String>,
        /// 只转这些图（`封包/成员`，如 bgd/bg01a.bmp，可多个；不分大小写）
        #[arg(long, value_name = "名字", num_args = 1..)]
        only: Vec<String>,
    },
    /// 回封：以游戏原封包为模板，把 pic\new 里的图换进去，写到 archive\out
    Import {
        /// 只打这些封包，默认 pic\new 里有图的全部
        arcs: Vec<String>,
        #[command(flatten)]
        opts: super::link::PackArgs,
    },
    /// 图库：列出立绘 / CG；--render 全部导出到 <工作目录>\gallery\{sprite,cg,other}
    Gallery {
        /// 把每张图写成 PNG
        #[arg(long)]
        render: bool,
    },
    /// CG / 立绘合成：按 params.dat 的 Pattern 叠图层，输出到 <工作目录>\gallery\{sprite,cg,other}（不用先导出图片）
    Compose {
        /// 输出目录（全部写在这里），默认按种类分到 <工作目录>\gallery\{sprite,cg,other}
        #[arg(short, long, value_name = "目录")]
        out: Option<PathBuf>,
        /// 只用原图（默认 pic\new 里有汉化图时用它）
        #[arg(long)]
        orig: bool,
    },
    /// 立绘查看器：在 vnab 的图形界面里浏览立绘与 CG 合成结果、换背景、看动画、导出 PNG（不用先导出图片；命令不等窗口关闭）
    Viewer {
        /// 只用原图（默认 pic\new 里有汉化图时用它）
        #[arg(long)]
        orig: bool,
    },
}

fn pick(game: &GameCtx, names: &[String]) -> Result<Vec<PathBuf>> {
    if names.is_empty() {
        return archives(game.root()?);
    }
    names.iter().map(|n| super::link::resolve_arc(game, PathBuf::from(n))).collect()
}

/// 暂存的封包文件：全部成功才统一替换到目标路径并记录增量底包指纹；中途失败、取消或提前退出时自动清理暂存文件。
struct StagedFiles(Vec<(PathBuf, PathBuf, PathBuf)>);

impl StagedFiles {
    fn temp_for(out: &Path, seq: usize) -> PathBuf {
        let name = out.file_name().unwrap_or_default().to_string_lossy();
        out.with_file_name(format!(".{name}.vnab-part-{}-{seq}", std::process::id()))
    }

    fn commit(mut self) -> Result<()> {
        for (orig, tmp, out) in self.0.drain(..) {
            std::fs::rename(&tmp, &out).map_err(|e| {
                let _ = std::fs::remove_file(&tmp);
                anyhow::Error::from(e).context(trf!("无法写入 {}", "cannot write {}", out.display()))
            })?;
            vnab_kit::incremental::record_base_stamp(&orig, &out)?;
        }
        Ok(())
    }
}

impl Drop for StagedFiles {
    fn drop(&mut self) {
        for (_, tmp, _) in &self.0 {
            let _ = std::fs::remove_file(tmp);
        }
    }
}

/// 把 `pic\new` 里的文件打回各自的封包：若 `archive\out\<封包>.arc` 已有对应当前原封包的增量结果则在其上叠加；
/// 全部验证并暂存成功再统一落盘，有一个失败就一个都不写。
fn import(game: &mut GameCtx, arcs: &[String], opts: super::link::PackArgs, task: &Task) -> Result<()> {
    let new = vnab_kit::pic::new_files(&game.work)?;
    if new.is_empty() {
        bail!("{}", vnab_kit::pic::nothing_new());
    }
    let all = archives(game.root()?)?;
    // pic\new 里有、游戏里没有的封包：打不进去。
    if let Some(lost) = new.keys().find(|k| !all.iter().any(|a| work::arc_name(a).eq_ignore_ascii_case(k))) {
        bail!(trf!("pic\\new\\{lost} 里有文件，但游戏目录里没有 {lost}.arc", "pic\\new\\{lost} has files, but the game has no {lost}.arc"));
    }
    let mut list = pick(game, arcs)?;
    list.retain(|a| new.keys().any(|k| k.eq_ignore_ascii_case(&work::arc_name(a))));
    if list.is_empty() {
        bail!("{}", trf!("pic\\new 里没有 {} 的图", "pic\\new has no pictures of {}", arcs.join(", ")));
    }
    let mut staged = StagedFiles(Vec::new());
    let mut done: Vec<(String, PathBuf, work::PackStats)> = Vec::new();
    for (idx, arc) in list.iter().enumerate() {
        task.check()?;
        let name = work::arc_name(arc);
        let Some(files) = new.iter().find(|(k, _)| k.eq_ignore_ascii_case(&name)).map(|x| x.1) else { continue };
        let out = ARCHIVE_OUT.under(&game.work).join(format!("{name}.arc"));
        let base = vnab_kit::incremental::base_archive(arc, &out, |p| Ok(crate::link::is_valid_archive(p)))?;
        let tmp = StagedFiles::temp_for(&out, idx);
        let res = work::pack_archive_with_key(&base, files, &tmp, || Ok(game.key()?.map(<[u8]>::to_vec)), opts.options(), task);
        match res {
            Ok(s) => {
                staged.0.push((arc.clone(), tmp, out.clone()));
                done.push((name, out, s));
            }
            Err(e) => {
                let _ = std::fs::remove_file(&tmp);
                task.item_failed(name, &e)?;
            }
        }
    }
    let failed = task.errors().len();
    if failed > 0 {
        drop(staged);
        task.error(Cat::Pack, vnab_kit::cli::nothing_written(failed));
        task.succeeded(done.len() as u64);
        return task.summary();
    }
    staged.commit()?;
    let (mut packed, mut replaced) = (0, 0);
    for (name, out, s) in done {
        task.put(Line::ok(Cat::Pack, format!("{name}.arc")).to(&out, &game.bases()).value(trf!("替换 {}", "replaced {}", ratio(s.replaced, s.entries))));
        packed += 1;
        replaced += s.replaced;
    }
    task.total(Line::ok(
        Cat::Pack,
        format!("{} · {}", crate::cmd::qty(packed, "封包", "archives"), trf!("替换 {}", "replaced {}", crate::cmd::qty(replaced, "成员", "members"))),
    ));
    task.summary()
}

/// 将 `fix_finish` 中的 PNG 转换回引擎格式并输出到 `new`。
fn convert(game: &mut GameCtx, arcs: &[String], only: &[String], task: &Task) -> Result<()> {
    if !arcs.is_empty() && !only.is_empty() {
        bail!(tr!("不能同时指定封包名和 --only", "cannot specify both archive names and --only"));
    }
    let key = game.key()?.map(<[u8]>::to_vec);
    let all = archives(game.root()?)?;
    let arc_of = |name: &str| all.iter().find(|a| work::arc_name(a).eq_ignore_ascii_case(name)).cloned();
    // 每个涉及到的封包只映射并解析一次，建好哈希表供所有图片并行复用。
    let opened: std::sync::Mutex<std::collections::HashMap<String, std::sync::Arc<work::OpenedArchive>>> =
        std::sync::Mutex::new(std::collections::HashMap::new());
    let mut jobs = vnab_kit::pic::finished(&game.work, only, |name| {
        let Some(a) = arc_of(name) else { return Ok(None) };
        let k = name.to_lowercase();
        let arc = {
            let mut guard = opened.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            match guard.get(&k) {
                Some(existing) => existing.clone(),
                None => {
                    let loaded = std::sync::Arc::new(work::OpenedArchive::open(&a)?);
                    guard.insert(k, loaded.clone());
                    loaded
                }
            }
        };
        arc.members(&game.work, key.as_deref()).map(Some)
    })?;
    let opened = opened.into_inner().unwrap_or_else(std::sync::PoisonError::into_inner);
    if !arcs.is_empty() {
        let wanted: Vec<String> = pick(game, arcs)?.iter().map(|a| work::arc_name(a)).collect();
        let missing: Vec<&str> = wanted.iter().filter(|w| !jobs.iter().any(|j| j.archive.eq_ignore_ascii_case(w))).map(String::as_str).collect();
        if !missing.is_empty() {
            bail!("{}", trf!("pic\\fix_finish 里没有 {} 的图", "pic\\fix_finish has no pictures of {}", missing.join(", ")));
        }
        jobs.retain(|j| wanted.iter().any(|w| j.archive.eq_ignore_ascii_case(w)));
    }
    vnab_kit::pic::convert(
        &game.work,
        &jobs,
        |j| {
            let arc = opened
                .get(&j.archive.to_lowercase())
                .ok_or_else(|| anyhow::anyhow!("{}", trf!("游戏里没有封包 {}", "the game has no archive {}", j.archive)))?;
            work::convert_one(&arc.original(&j.member, key.as_deref())?, j)
        },
        task,
    )?;
    Ok(())
}

pub fn run(game: &mut GameCtx, cmd: PicCmd, task: &Task) -> Result<()> {
    match cmd {
        PicCmd::Export { arcs, level, only } => {
            if !only.is_empty() && arcs.len() != 1 {
                bail!(tr!("--only 要和一个封包一起用", "--only needs exactly one archive"));
            }
            let level = match level.as_str() {
                "fast" => Level::Fast,
                "best" => Level::Best,
                other => bail!(trf!("PNG 压缩级别只能是 fast 或 best，不是“{other}”", "PNG level must be fast or best, not \"{other}\"")),
            };
            let key = game.key()?.map(<[u8]>::to_vec);
            let list = pick(game, &arcs)?;
            workplace::make_pic_dirs(&game.work)?;
            let png_root = PIC_PNG.under(&game.work);
            let (mut done, mut pictures) = (0, 0);
            for arc in &list {
                task.check()?;
                let name = work::arc_name(arc);
                task.stage(&name, 0);
                let (s, errors) = match work::export_archive(arc, &game.work, key.as_deref(), level, &only, task) {
                    Ok(r) => r,
                    // 导出全部时，打不开的封包记下来跳过，不影响别的。
                    Err(e) if arcs.is_empty() => {
                        task.end_quiet();
                        task.item_failed(&name, &e)?;
                        continue;
                    }
                    Err(e) => return Err(e),
                };
                if let Some(at) = s.truncated {
                    task.item_failed(
                        &name,
                        &anyhow::anyhow!(
                            "{}",
                            trf!(
                                "封包不完整 — 条目表在 0x{at:X} 处断掉，文件可能被截断了，只导出前面完整的成员",
                                "incomplete archive — the entry table breaks off at 0x{at:X}, the file was probably truncated; only the complete members before it were exported"
                            )
                        ),
                    )?;
                }
                task.end(
                    Line::ok(
                        Cat::Export,
                        tr!(
                            format!("{name}.arc（{} 帧 · 跳过 {} 非图）", count(s.frames), count(s.skipped)),
                            format!(
                                "{name}.arc ({} · {} skipped)",
                                crate::cmd::qty(s.frames, "帧", "frames"),
                                crate::cmd::qty(s.skipped, "非图", "non-images")
                            )
                        ),
                    )
                    .to(&png_root.join(&name), &game.bases())
                    .value(crate::cmd::qty(s.pictures, "张图", "images")),
                );
                for (member, e) in &errors {
                    task.item_failed(format!("{name}:{member}"), e)?;
                }
                done += 1;
                pictures += s.pictures;
            }
            task.info(
                Cat::Note,
                trf!(
                    "修好的图按 pic\\png 里的名字放进 {}，然后运行 vnab params pic convert，再 vnab params pic import",
                    "Put the finished pictures into {} under the names they have in pic\\png, then run vnab params pic convert, then vnab params pic import",
                    PIC_FIX_FINISH.rel()
                ),
            );
            task.total(
                Line::ok(Cat::Export, format!("{} · {}", crate::cmd::qty(done, "封包", "archives"), crate::cmd::qty(pictures, "张图", "images")))
                    .to(&png_root, &game.bases()),
            );
            task.summary()?;
        }
        PicCmd::Convert { arcs, only } => convert(game, &arcs, &only, task)?,
        PicCmd::Import { arcs, opts } => import(game, &arcs, opts, task)?,
        PicCmd::Compose { out, orig } => {
            let params = game.params()?.clone();
            task.stage(tr!("合成", "Compose"), 0);
            let root = game.root()?.to_path_buf();
            let s = crate::compose::compose(&root, &game.work, &params, out.as_deref(), !orig, task)?;
            let shown = out.unwrap_or_else(|| workplace::GALLERY.under(&game.work));
            task.end(
                Line::ok(Cat::Export, trf!("合成图库（CG {} 组 · 其他 {} 组）", "Composed gallery ({} CG sets · {} other sets)", count(s.cg), count(s.other)))
                    .to(&shown, &game.bases())
                    .value(crate::cmd::qty(s.images, "张图", "images")),
            );
            task.summary()?;
        }
        PicCmd::Gallery { render } => {
            let (root, work) = (game.root()?.to_path_buf(), game.work.clone());
            let v = crate::gallery::ParamsGallery::open(&root, &work, game.params()?, true, task)?;
            vnab_kit::gallery::run(&v, &work, &[&work, &root], render, |_| usize::MAX, task)?;
        }
        PicCmd::Viewer { orig } => vnab_kit::cli::viewer(game.root()?, Some(&game.work), orig, task)?,
    }
    Ok(())
}
