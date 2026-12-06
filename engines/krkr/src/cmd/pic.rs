//! `pic`：图片导出 PNG、修好的 PNG 转回引擎格式、回封，图库。修图流程见 [`vnab_kit::pic`]。
//!
//! 导出到 `pic\png\<封包>\`：普通图片是 `<成员>.png`；PIMG、`.dpak` 这些装着图片的 PSB 是 `<成员>\<键>.png`
//! （可以改了转回，尺寸不能变），PIMG 另有拼好的 `<成员>.png`（只供查看）；`.dref`、图层表是拼好的 `<成员>.png`
//! （只供查看）。Live2D 的包（`.l2d`）、E-mote 和动作是默认姿势的 `<成员>.png`（只供查看）和各张贴图 `<成员>\…png`。
//! 能转回的：普通图片（[`Shape::Single`]）、装着图片的 PSB 和 Live2D 包里的贴图（[`Shape::Folder`]；贴图照原来的 KTX 格式编，
//! 见 `vnab_model::live2d::work::convert_textures`）。

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, Result, bail, ensure};
use clap::Subcommand;
use rayon::prelude::*;
use vnab_core::Task;
use vnab_core::browse::LayerTree;
use vnab_core::log::{Cat, Group, Line, Table, count, items};
use vnab_core::workplace::{self, PIC_PNG, PIC_PREVIEW};
use vnab_kit::pic::{Job, Shape};

use crate::game::{Game, ext_of};
use crate::ops::{Kind, detect_member};
use crate::psb::Psb;
use crate::{compose, emote, fsx, images, layered, live2d, pimg, pimg_io, sheet, xp3};

#[derive(Subcommand)]
pub enum PicCmd {
    /// 图片导出 PNG，写到 <工作目录>\pic\png\<封包>\<成员>.png；PSB、Live2D 另出里面的图 <成员>\<键>.png
    Export {
        /// 封包名或封包文件，可多个；默认全部封包里的图片
        arcs: Vec<String>,
        /// 只处理这个成员（成员名，不分大小写；以 / 结尾的是文件夹，它下面的全部成员），可写多次；默认全部
        #[arg(long, value_name = "成员")]
        only: Vec<String>,
    },
    /// 转回引擎格式：<工作目录>\pic\fix_finish 里修好的 PNG 按原成员的格式转回，写到 <工作目录>\pic\new\<封包>\<成员>
    Convert {
        /// 只转这些图（封包/成员，如 data/bgimage/room.tlg，可写多次；不分大小写）；默认 fix_finish 里的全部
        #[arg(long, value_name = "成员")]
        only: Vec<String>,
    },
    /// 用 <工作目录>\pic\new 里的图替换原成员，回封到 <工作目录>\archive\out\
    Import {
        /// 封包名或封包文件，可多个；默认全部
        arcs: Vec<String>,
    },
    /// 分层图（PIMG、图层表）列出图层：序号、层组缩进、名字、位置、大小、不透明度、混合模式、显示状态、属性
    Layers {
        /// 成员名（虚拟路径或文件名，不分大小写）
        member: String,
        /// 在这个封包里找（默认是引擎实际用的那一份）
        #[arg(long, value_name = "封包")]
        arc: Option<String>,
    },
    /// 分层图按显隐导出整图 PNG，或导出单层 PNG，写到 <工作目录>\pic\layers\<成员>\
    Compose {
        /// 成员名（虚拟路径或文件名，不分大小写）
        member: String,
        /// 在这个封包里找（默认是引擎实际用的那一份）
        #[arg(long, value_name = "封包")]
        arc: Option<String>,
        /// 只显示这一层：它和它的各级层组显示，别的隐藏（同 Photoshop 的 Alt + 点眼睛）；在 --show、--hide 之前做
        #[arg(long, value_name = "图层")]
        solo: Option<String>,
        /// 显示这一层（序号、名字或 层组/名字），可写多次；层组隐藏时里面的层照样不画
        #[arg(long, value_name = "图层")]
        show: Vec<String>,
        /// 隐藏这一层，可写多次
        #[arg(long, value_name = "图层")]
        hide: Vec<String>,
        /// 导出这一层自己的图（图自己的大小）到 <序号>_<名字>.png，可写多次；写了就不导出整图
        #[arg(long, value_name = "图层")]
        layer: Vec<String>,
        /// 整图写到这个文件（默认是上面文件夹里的 <成员名>.png）
        #[arg(long, value_name = "文件")]
        out: Option<PathBuf>,
    },
    /// 图库：按资源目录列出立绘 / CG / 背景
    Gallery {
        /// 把每张图写到 <工作目录>\gallery\sprite、cg、other（对应查看器三页）
        #[arg(long)]
        render: bool,
    },
    /// 立绘查看器：图形界面（pic\new 里有汉化后的图时显示它）
    Viewer {
        /// 只看原图，不用 pic\new 里的图
        #[arg(long)]
        orig: bool,
    },
}

pub fn run(game: &Arc<Game>, cmd: PicCmd, task: &Task) -> Result<()> {
    match cmd {
        PicCmd::Export { arcs, only } => export(game, &arcs, &only, task),
        PicCmd::Convert { only } => convert(game, &only, task),
        PicCmd::Import { arcs } => import(game, &arcs, task),
        PicCmd::Layers { member, arc } => list_layers(game, &member, arc.as_deref(), task),
        PicCmd::Compose { member, arc, solo, show, hide, layer, out } => {
            let pick = Pick { solo, show, hide, layer, out };
            compose_layers(game, &member, arc.as_deref(), &pick, task)
        }
        PicCmd::Gallery { render } => gallery(game, render, task),
        PicCmd::Viewer { orig } => vnab_kit::cli::viewer(&game.root, Some(&game.work), orig, task),
    }
}

/// PSB 根上的图片资源：(键, 内容)。没有图片资源的给空；有图片又有认不出的资源的报错（不静默漏导）。
fn pictures(psb: &Psb) -> Result<Vec<(&str, &[u8])>> {
    let list = psb.root.dict().unwrap_or_default().iter().filter_map(|(k, v)| Some((k.as_str(), psb.resource(v)?)));
    let (known, other): (Vec<_>, Vec<_>) = list.partition(|(_, b)| images::detect(b).is_some());
    if !known.is_empty() && !other.is_empty() {
        let names: Vec<&str> = other.iter().map(|x| x.0).collect();
        bail!("{}", trf!("PSB 里这些资源不是支持的图片格式：{}", "these PSB resources are not known pictures: {}", names.join(tr!("，", ", "))));
    }
    Ok(known)
}

fn export(game: &Game, arcs: &[String], only: &[String], task: &Task) -> Result<()> {
    workplace::make_pic_dirs(&game.work)?;
    let (mut archives, mut total) = (0, 0);
    let picked = game.pick(arcs)?;
    let live = super::live(arcs, only);
    super::check_only(game, &picked, only, live)?;
    let cache = compose::Cache::default();
    for a in picked {
        task.check()?;
        let arc = game.archive(a)?;
        let list = super::members(game, a, only, live)?;
        if list.is_empty() || !super::readable(arc, task)? {
            continue;
        }
        let dir = super::out_dir(game, PIC_PNG, arc);
        let preview_dir = super::out_dir(game, PIC_PREVIEW, arc);
        let png_path = |name: &str| super::member_path(&dir, &workplace::png_name(name));
        let preview_path = |name: &str| super::member_path(&preview_dir, &workplace::png_name(name));
        let layer_dir = |name: &str| super::member_path(&dir, name);
        let paths: Vec<(String, PathBuf)> = list.iter().map(|&i| Ok((arc.entry(i)?.name.clone(), png_path(&arc.entry(i)?.name)?))).collect::<Result<_>>()?;
        if let Err(e) = super::unique_paths(paths.iter().map(|(n, p)| (n.as_str(), p.as_path()))) {
            task.item_failed(arc.name(), &e)?;
            continue;
        }
        task.stage(&arc.name(), list.len() as u64);
        let done: Vec<Option<usize>> = list
            .into_par_iter()
            .map(|i| {
                let name = arc.entry(i).map(|e| e.name.clone()).unwrap_or_default();
                let r = task.each(&name, || -> Result<usize> {
                    // 拼起来的图（PIMG、dref、图层表、动画静帧）只供查看，写到 pic\preview，不污染 pic\png。
                    let composed = || -> Result<usize> {
                        let Some(plan) = compose::plan(game, &cache, a, i)? else { return Ok(0) };
                        fsx::write(&preview_path(&name)?, &images::to_png(&compose::render(game, &cache, &plan)?)?)?;
                        Ok(1)
                    };
                    match detect_member(&name, &arc.head(i, 64)?) {
                        Kind::Image(f) => {
                            let b = arc.read(i)?;
                            // PNG 原样写出，其余解码再编。
                            let png = if f == images::Format::Png { b } else { images::to_png(&images::decode(&b)?)? };
                            fsx::write(&png_path(&name)?, &png)?;
                            Ok(1)
                        }
                        Kind::Psb => {
                            let psb = game.parse_psb(&arc.read(i)?)?;
                            if emote::is_motion(&psb) {
                                let p = emote::Package { model: emote::Model::open(&psb)?, psb: Arc::new(psb) };
                                let sub = layer_dir(&name)?;
                                for icon in &p.model.icons {
                                    let t = icon.decode(&p.psb)?;
                                    let png = images::to_png(&images::Image { width: t.width, height: t.height, rgba: t.rgba })?;
                                    fsx::write(&super::member_path(&sub, &format!("{}.png", icon.name))?, &png)?;
                                }
                                let (_, play) =
                                    p.model.plays().into_iter().next().context(tr!("动作文件里没有能放的", "nothing to play in the motion file"))?;
                                fsx::write(&preview_path(&name)?, &images::to_png(&p.still(&play, u32::MAX, task)?)?)?;
                                return Ok(1);
                            }
                            if pimg::is_pimg(&psb) {
                                let sub = layer_dir(&name)?;
                                pimg_io::export_layers_dir(&psb, &sub)?;
                                composed()?;
                                return Ok(1);
                            }
                            let list = pictures(&psb)?;
                            if list.is_empty() {
                                return Ok(0);
                            }
                            let sub = layer_dir(&name)?;
                            pimg_io::export_dpak_dir(game, a, i, &sub, false)?;
                            Ok(1)
                        }
                        Kind::DataPack => composed(),
                        Kind::Text if ext_of(&name) == "dref" => composed(),
                        Kind::Text if sheet::is_table(game, a, i)? => composed(),
                        Kind::Other if ext_of(&name) == "l2d" => {
                            let p = live2d::Package::open(arc.read(i)?)?;
                            let sub = layer_dir(&name)?;
                            for (key, b) in p.pictures() {
                                fsx::write(&super::member_path(&sub, &format!("{key}.png"))?, &images::to_png(&images::decode(&b?)?)?)?;
                            }
                            fsx::write(&preview_path(&name)?, &images::to_png(&live2d::still(&p, None, u32::MAX)?)?)?;
                            Ok(1)
                        }
                        _ => Ok(0),
                    }
                });
                task.advance(1);
                r
            })
            .collect::<Result<_, _>>()?;
        let ok: usize = done.into_iter().flatten().sum();
        super::end_archive(game, arc, task, Cat::Export, &dir, ok, PICTURES);
        archives += usize::from(ok > 0);
        total += ok;
    }
    super::put_total(task, Line::ok(Cat::Export, super::archives_and(archives, total, PICTURES)));
    task.summary()
}

/// 改过的 PNG 编回原来的格式（原来是 PNG 的照原来的颜色类型、位深、附加块，装不下报错）：(新内容, 和原图一样)。
/// 和原图像素一样的给原来的字节。`same_size`：尺寸不能变（PSB 里的图）。
fn encode_back(file: &Path, old: &[u8], same_size: bool) -> Result<(Vec<u8>, bool)> {
    let png = fsx::read(file)?;
    let new = images::decode(&png).with_context(|| file.display().to_string())?;
    let was = images::decode(old)?;
    if was == new {
        return Ok((old.to_vec(), true));
    }
    ensure!(
        !same_size || (was.width, was.height) == (new.width, new.height),
        "{}",
        trf!("{}：图层的尺寸不能变（应当是 {}×{}）", "{}: a layer must keep its size ({}×{})", file.display(), was.width, was.height)
    );
    Ok((images::encode_like(&new, old).with_context(|| file.display().to_string())?, false))
}

/// `pic\fix_finish`、`pic\new` 下第一层的目录名 → 游戏的封包：键（[`Game::key`]）就是它的，或者键在它下面
/// （`arc\voice.xp3` 的键是 `arc/voice`，成员前面带上 `voice/`）。(封包序号, 成员名前面要加的)。
fn archives_under(game: &Game, top: &str) -> Vec<(usize, String)> {
    let top = xp3::normal(top);
    let mut out = Vec::new();
    for (a, arc) in game.archives.iter().enumerate() {
        let key = xp3::normal(&game.key(arc));
        if key == top {
            out.push((a, String::new()));
        } else if let Some(rest) = key.strip_prefix(&format!("{top}/")) {
            out.push((a, format!("{rest}/")));
        }
    }
    out
}

/// 能转回的图成员和样子：普通图片一张，装着图片的 PSB 一个目录。成员名带上 [`archives_under`] 的前缀。
fn shapes(game: &Game, top: &str) -> Result<Option<Vec<(String, Shape)>>> {
    let under = archives_under(game, top);
    if under.is_empty() {
        return Ok(None);
    }
    let mut out = Vec::new();
    for (a, prefix) in under {
        let arc = game.archive(a)?;
        if arc.scheme.is_none() {
            continue;
        }
        for i in super::members(game, a, &[], false)? {
            let name = &arc.entry(i)?.name;
            let shape = match detect_member(name, &arc.head(i, 64)?) {
                Kind::Image(_) => Shape::Single,
                // PSB 里的图、Live2D 包里的贴图：一个目录。
                Kind::Psb => Shape::Folder,
                Kind::Other if super::l2d::is_package(name) => Shape::Folder,
                _ => continue,
            };
            let safe = super::member_rel(name)?;
            out.push((format!("{prefix}{safe}"), shape));
        }
    }
    Ok(Some(out))
}

/// 预建 `(第一层目录, 规范化成员名) -> [(封包, 成员)]` 哈希索引，使批量 `convert` / `import` 定位成员为 O(1)。
struct NewIndex(std::collections::HashMap<(String, String), Vec<(usize, usize)>>);

impl NewIndex {
    fn build(game: &Game) -> Result<Self> {
        let mut map: std::collections::HashMap<(String, String), Vec<(usize, usize)>> = std::collections::HashMap::new();
        for (a, arc) in game.archives.iter().enumerate() {
            let key = xp3::normal(&game.key(arc));
            let (top, prefix) = match key.split_once('/') {
                Some((t, rest)) => (t.to_owned(), format!("{rest}/")),
                None => (key, String::new()),
            };
            for i in super::members(game, a, &[], false)? {
                let name = &arc.entry(i)?.name;
                let k1 = format!("{prefix}{}", xp3::normal(name));
                map.entry((top.clone(), k1.clone())).or_default().push((a, i));
                if let Ok(safe) = super::member_rel(name) {
                    let k2 = format!("{prefix}{}", xp3::normal(&safe));
                    if k2 != k1 {
                        map.entry((top.clone(), k2)).or_default().push((a, i));
                    }
                }
            }
        }
        Ok(Self(map))
    }

    fn locate(&self, top: &str, member: &str) -> Result<(usize, usize)> {
        let key = (xp3::normal(top), xp3::normal(member));
        match self.0.get(&key).map(Vec::as_slice).unwrap_or_default() {
            [one] => Ok(*one),
            [] => bail!("{}", trf!("{top}/{member}：游戏里没有这个成员", "{top}/{member}: the game has no such member")),
            _ => bail!("{}", trf!("{top}/{member}：几个封包里都有，定不了是哪个", "{top}/{member}: several archives have it; cannot tell which")),
        }
    }
}

/// 一项转回：普通图片按原格式编回；`.pimg` 支持 `layers.toml` 目录、旧式 `<键>.png` 目录与 `.psd`；
/// `.dpak` 支持 `diff.toml` 目录（切片与合图差分）及旧式 `<键>.png` 目录；E-mote / 动作文件支持贴图图标写回。
fn convert_one(game: &Game, index: &NewIndex, job: &Job) -> Result<(Vec<u8>, bool)> {
    let (a, i) = index.locate(&job.archive, &job.member)?;
    let old = game.archive(a)?.read(i)?;
    match job.shape {
        Shape::Single => encode_back(&job.path, &old, false),
        // Live2D 的包：贴图换成改过的（KTX 照原来的格式、级数编，尺寸不能变），别的文件逐字节照旧。
        Shape::Folder if super::l2d::is_package(&job.member) => {
            let decode = |b: &[u8]| images::decode(b).map(|i| vnab_model::texture::Image { width: i.width, height: i.height, rgba: i.rgba });
            let encode = |i: &vnab_model::texture::Image, old: &[u8]| {
                images::encode_like(&images::Image { width: i.width, height: i.height, rgba: i.rgba.clone() }, old)
            };
            match vnab_model::live2d::work::convert_textures(old.clone(), &job.path, &decode, &encode)? {
                Some(new) => Ok((new, false)),
                None => Ok((old, true)),
            }
        }
        Shape::Folder => {
            // 1) `<成员>.psd` 文件直接导入回 `.pimg`。
            if job.path.is_file() && job.path.extension().is_some_and(|e| e.eq_ignore_ascii_case("psd")) {
                let rebuilt = pimg_io::import_psd(&old, &job.path)?;
                let same = rebuilt == old;
                return Ok((rebuilt, same));
            }
            // 2) `<成员>\layers.toml` 自由编辑目录导入回 `.pimg`。
            if job.path.join(pimg_io::LAYERS_TOML).is_file() {
                let rebuilt = pimg_io::import_layers_dir(&old, &job.path)?;
                let same = rebuilt == old;
                return Ok((rebuilt, same));
            }
            // 3) `<成员>\diff.toml` 自由编辑目录导入回 `.dpak`。
            if job.path.join(pimg_io::DIFF_TOML).is_file() {
                let rebuilt = pimg_io::import_dpak_dir(game, &old, &job.path)?;
                let same = rebuilt == old;
                return Ok((rebuilt, same));
            }
            let mut psb = game.parse_psb(&old)?;
            // 4) E-mote / 动作文件：按原格式（未压缩 BGRA / `RL`）写回已修改的图标贴图。
            if emote::is_motion(&psb) {
                let model = emote::Model::open(&psb)?;
                let mut by_file: BTreeMap<String, usize> = BTreeMap::new();
                for (idx, icon) in model.icons.iter().enumerate() {
                    let rel = super::member_path(Path::new(""), &format!("{}.png", icon.name))?;
                    by_file.insert(rel.to_string_lossy().to_lowercase(), idx);
                }
                let mut stray = Vec::new();
                let mut changed = false;
                for rel in workplace::files_under(&job.path)? {
                    match by_file.get(&rel.to_string_lossy().to_lowercase()) {
                        Some(&idx) => {
                            let file = job.path.join(&rel);
                            let img = images::decode(&fsx::read(&file)?).with_context(|| file.display().to_string())?;
                            if model.icons[idx].encode_into(&mut psb, &img)? {
                                changed = true;
                            }
                        }
                        None => stray.push(rel.display().to_string()),
                    }
                }
                ensure!(
                    stray.is_empty(),
                    "{}",
                    trf!(
                        "{} 不匹配动作文件里的任何贴图：{}",
                        "{} match no icon in the motion file: {}",
                        items(stray.len(), "文件", "files"),
                        stray.join(tr!("，", ", "))
                    )
                );
                if !changed {
                    return Ok((old, true));
                }
                return Ok((psb.build()?, false));
            }
            bail!(
                "{}",
                tr!(
                    "目录缺少 layers.toml 或 diff.toml 清单，请重新导出后再转换",
                    "Directory is missing layers.toml or diff.toml manifest; please re-export first"
                )
            )
        }
    }
}

/// `pic convert`：fix_finish → new（全部转好才写，不匹配任何成员的报错）。
fn convert(game: &Game, only: &[String], task: &Task) -> Result<()> {
    let jobs = vnab_kit::pic::finished(&game.work, only, |top| shapes(game, top))?;
    let index = NewIndex::build(game)?;
    vnab_kit::pic::convert(&game.work, &jobs, |job| convert_one(game, &index, job), task)?;
    task.summary()
}

/// `pic import`：pic\new 里的图换进各自的封包，回封到 archive\out。有一项不匹配任何成员就什么都不写。
fn import(game: &Game, arcs: &[String], task: &Task) -> Result<()> {
    let new = vnab_kit::pic::new_files(&game.work)?;
    ensure!(!new.is_empty(), "{}", vnab_kit::pic::nothing_new());
    let picked: BTreeSet<usize> = game.pick(arcs)?.into_iter().collect();
    let index = NewIndex::build(game)?;
    let mut changes: BTreeMap<usize, BTreeMap<usize, Vec<u8>>> = BTreeMap::new();
    let mut bad = Vec::new();
    for (top, list) in &new {
        for (member, path) in list {
            match index.locate(top, member) {
                Ok((a, i)) if picked.contains(&a) => {
                    let arc = game.archive(a)?;
                    ensure!(super::readable(arc, task)?, "{}", trf!("{} 无法读取，未回封", "{} cannot be read; nothing was repacked", arc.name()));
                    let b = fsx::read(path)?;
                    if b != arc.read(i)? {
                        changes.entry(a).or_default().insert(i, b);
                    }
                }
                Ok(_) => {}
                Err(e) => bad.push(format!("{e:#}")),
            }
        }
    }
    ensure!(
        bad.is_empty(),
        "{}",
        trf!(
            "{} 里有 {} 不匹配任何成员，什么都没写：{}",
            "{} has {} matching no member; nothing was written: {}",
            workplace::PIC_NEW.rel(),
            items(bad.len(), "文件", "files"),
            bad.join(tr!("；", "; "))
        )
    );
    let done = super::repack_all(game, changes.into_iter().collect(), task)?;
    if done.archives == 0 && task.errors().is_empty() {
        task.info(Cat::Skip, tr!("pic\\new 与原成员一致，无变更", "pic\\new matches originals; unchanged"));
    }
    done.total(task, Cat::Pack);
    task.summary()
}

/// 找成员：写了封包的在那个封包里找，否则是引擎实际用的那一份。
pub(super) fn locate(game: &Game, member: &str, arc: Option<&str>) -> Result<(usize, usize)> {
    let missing = || trf!("找不到成员 {member}", "member {member} not found");
    let Some(arc) = arc else { return game.find(member).with_context(missing) };
    // 写全的成员名，或者只写文件名（和不写封包时一样）；只写文件名对上几个的报错。
    let n = crate::xp3::normal(member);
    let mut hits = Vec::new();
    for a in game.pick(&[arc.to_owned()])? {
        let list = super::members(game, a, &[], false)?;
        let names: Vec<(usize, String)> = list.into_iter().map(|i| Ok((i, crate::xp3::normal(&game.archive(a)?.entry(i)?.name)))).collect::<Result<_>>()?;
        match names.iter().find(|(_, x)| *x == n) {
            Some((i, _)) => hits.push((a, *i)),
            None => hits.extend(names.iter().filter(|(_, x)| x.rsplit('/').next() == Some(n.as_str())).map(|(i, _)| (a, *i))),
        }
    }
    match hits.as_slice() {
        [one] => Ok(*one),
        [] => bail!("{}", missing()),
        _ => bail!("{}", trf!("封包里有几个 {member}，写全成员名", "several members named {member} in the archive; give the full name")),
    }
}

/// 一张分层图；不是的报错。
fn open_layers(game: &Arc<Game>, member: &str, arc: Option<&str>) -> Result<(usize, usize, layered::Layers)> {
    let (a, i) = locate(game, member, arc)?;
    let name = game.archive(a)?.entry(i)?.name.clone();
    let l = layered::Layers::of_member(game, a, i)
        .with_context(|| name.clone())?
        .with_context(|| trf!("{name} 不是分层图（PIMG、图层表）", "{name} is not a layered picture (PIMG, layer table)"))?;
    Ok((a, i, l))
}

fn list_layers(game: &Arc<Game>, member: &str, arc: Option<&str>, task: &Task) -> Result<()> {
    let (a, i, l) = open_layers(game, member, arc)?;
    let arc = game.archive(a)?;
    let shown = l.pimg.shown();
    let mut table = Table::new(&[
        tr!("序号>", "No.>"),
        tr!("图层", "Layer"),
        tr!("种类", "Kind"),
        tr!("位置>", "Position>"),
        tr!("大小>", "Size>"),
        tr!("不透明度>", "Opacity>"),
        tr!("混合", "Blend"),
        tr!("显示", "Visible"),
        tr!("属性", "Properties"),
    ]);
    // 和图形界面的图层面板一样的次序。
    for (k, depth) in LayerTree(&l.layers).rows() {
        let x = &l.layers[k];
        let eye = match (x.visible, shown[k]) {
            (true, true) => tr!("显示", "shown"),
            (true, false) => tr!("显示 — 层组隐藏，不画", "shown — group hidden, not drawn"),
            (false, _) => tr!("隐藏", "hidden"),
        };
        let what = if x.group {
            tr!("层组", "group")
        } else if x.pixels {
            tr!("图", "image")
        } else {
            tr!("没有图", "no image")
        };
        table.row([
            k.to_string(),
            format!("{}{}", "  ".repeat(depth), x.name),
            what.to_owned(),
            format!("{}, {}", x.left, x.top),
            format!("{}×{}", x.width, x.height),
            x.opacity.to_string(),
            x.blend.clone(),
            eye.to_owned(),
            x.props.iter().map(|(k, v)| format!("{k}{}{v}", tr!("：", ": "))).collect::<Vec<_>>().join(tr!("；", "; ")),
        ]);
    }
    let text = trf!("{}（{}×{}，{}）", "{} ({}×{}, {})", arc.entry(i)?.name, l.width, l.height, game.shown(&arc.path));
    let head = Line::info(Cat::List, text).value(super::qty(l.layers.len(), "图层", "layers"));
    let mut group = Group::new(head).all().open().with(table);
    // 根上的未解析字段、没有图层引用的图像资源（和预览的属性区一样）。
    for n in layered::root_notes(&l.pimg) {
        let (label, value, _) = vnab_core::browse::split_prop(&n);
        group.push(Line::info(Cat::List, label.map_or_else(|| value.to_owned(), |l| format!("{l}{}{value}", tr!("：", ": ")))));
    }
    task.put(group);
    Ok(())
}

/// `pic compose` 的选项。
struct Pick {
    solo: Option<String>,
    show: Vec<String>,
    hide: Vec<String>,
    layer: Vec<String>,
    out: Option<PathBuf>,
}

/// 各层自己的显示状态：文件里写的，先做 `solo`，再照 `show`、`hide` 改（同一层又显示又隐藏报错）。
fn own_of(l: &layered::Layers, p: &Pick) -> Result<Vec<bool>> {
    let mut own: Vec<bool> = l.layers.iter().map(|x| x.visible).collect();
    if let Some(s) = &p.solo {
        own = LayerTree(&l.layers).solo(&own, l.find(s)?);
    }
    let show: Vec<usize> = p.show.iter().map(|s| l.find(s)).collect::<Result<_>>()?;
    let hide: Vec<usize> = p.hide.iter().map(|s| l.find(s)).collect::<Result<_>>()?;
    if let Some(k) = show.iter().find(|k| hide.contains(k)) {
        bail!("{}", trf!("图层 {} 又要显示又要隐藏", "layer {} is both shown and hidden", l.path(*k)));
    }
    for k in show {
        own[k] = true;
    }
    for k in hide {
        own[k] = false;
    }
    Ok(own)
}

fn compose_layers(game: &Arc<Game>, member: &str, arc: Option<&str>, p: &Pick, task: &Task) -> Result<()> {
    let (a, i, l) = open_layers(game, member, arc)?;
    let name = game.archive(a)?.entry(i)?.name.clone();
    let dir = super::layers_dir(game, &name)?;
    if !p.layer.is_empty() {
        ensure!(
            p.solo.is_none() && p.show.is_empty() && p.hide.is_empty() && p.out.is_none(),
            "{}",
            tr!(
                "--layer 导出单层，不能和 --solo、--show、--hide、--out 一起写",
                "--layer exports single layers; it cannot be combined with --solo, --show, --hide, --out"
            )
        );
        let bases = game.bases();
        let mut table = Table::new(&[tr!("图层", "Layer"), tr!("位置>", "Position>"), tr!("大小>", "Size>"), tr!("文件", "File")]);
        for s in &p.layer {
            let k = l.find(s)?;
            let f = l.source.layer(k).with_context(|| l.path(k))?;
            let file = layered::layer_file(&dir, k, &l.layers[k].name)?;
            let image = images::Image { width: f.width, height: f.height, rgba: f.pixels };
            fsx::write(&file, &images::to_png(&image)?)?;
            let at = format!("{}, {}", l.layers[k].left, l.layers[k].top);
            table.row([l.path(k), at, format!("{}×{}", image.width, image.height), vnab_core::log::path(&file, &bases)]);
        }
        let head = Line::ok(Cat::Export, name.clone()).to(&dir, &bases).value(super::qty(table.rows.len(), "图层", "layers"));
        task.put(Group::new(head).all().open().with(table));
        return Ok(());
    }
    let own = own_of(&l, p)?;
    let f = l.source.compose(&own)?;
    let file = match &p.out {
        Some(o) => o.clone(),
        None => {
            let leaf = name.rsplit(['/', '\\']).next().unwrap_or(&name);
            let stem = leaf.rsplit_once('.').map_or(leaf, |x| x.0);
            super::member_path(&dir, &format!("{stem}.png"))?
        }
    };
    fsx::write(&file, &images::to_png(&images::Image { width: f.width, height: f.height, rgba: f.pixels })?)?;
    let on: Vec<String> = l.pimg.shown_with(&own).iter().enumerate().filter(|(k, s)| **s && l.layers[*k].pixels).map(|(k, _)| l.path(k)).collect();
    let head = Line::ok(Cat::Export, name.clone()).to(&file, &game.bases()).value({
        let w = vnab_core::log::noun(on.len(), "layers");
        trf!("绘制 {} 层", "{} {w} drawn", count(on.len()))
    });
    task.put(Group::new(head).list(&on));
    Ok(())
}

fn gallery(game: &Arc<Game>, render: bool, task: &Task) -> Result<()> {
    let v = crate::viewer::Viewer::new(game)?;
    vnab_kit::gallery::run(&v, &game.work, &game.bases(), render, |key| v.stills(key), task)
}

/// 图（导出的 PNG）。
const PICTURES: (&str, &str) = ("张图", "pictures");
