//! `l2d`：Live2D 模型（`.l2d` 成员）。命令的定义在 [`vnab_kit::l2d`]，导出、编回、概览、信息流在
//! [`vnab_model::live2d::work`]；这里只找出成员、读字节、回封。

use std::collections::BTreeMap;
use std::sync::Arc;

use anyhow::{Context, Result};
use rayon::prelude::*;
use vnab_core::Task;
use vnab_core::log::{Cat, Group, Line};
use vnab_core::workplace::{self, Text};
use vnab_kit::l2d::L2dCmd;
use vnab_model::live2d::flow;
use vnab_model::live2d::package::Package;
use vnab_model::live2d::work::{self, Built, Member};

use crate::fsx;
use crate::game::{Game, ext_of};

/// 模型（导出、编回的包）。
const MODELS: (&str, &str) = ("模型", "models");

pub fn run(game: &Arc<Game>, cmd: L2dCmd, task: &Task) -> Result<()> {
    match cmd {
        L2dCmd::Export { arcs, only } => export(game, &arcs, &only, task),
        L2dCmd::Import { arcs } => import(game, &arcs, task),
        L2dCmd::Info { member, arc } => info(game, &member, arc.as_deref(), task),
        L2dCmd::Flow { member, arc, param } => show_flow(game, &member, arc.as_deref(), param.as_deref(), task),
    }
}

/// 是不是 Live2D 的包（`.l2d`）。
pub fn is_package(name: &str) -> bool {
    ext_of(name) == "l2d"
}

/// 是不是独立 `.moc3` 模型文件。
pub fn is_moc3(name: &str) -> bool {
    ext_of(name) == "moc3"
}

/// 是不是 Live2D 包或独立 `.moc3`。
pub fn is_model(name: &str) -> bool {
    is_package(name) || is_moc3(name)
}

/// 一个封包里的 Live2D 包或独立 `.moc3`。
fn models(game: &Game, a: usize, only: &[String], live: bool) -> Result<Vec<usize>> {
    let arc = game.archive(a)?;
    Ok(super::members(game, a, only, live)?.into_iter().filter(|i| arc.entry(*i).is_ok_and(|e| is_model(&e.name))).collect())
}

fn moc3_toml_rel(key: &str, name: &str) -> Result<std::path::PathBuf> {
    workplace::join_member(&workplace::join_member(std::path::Path::new(""), key)?, &format!("{name}.toml"))
}

/// GUI `write_item("save_live2d", ...)` 共享 TOML 契约：按参数 ID / 部件 ID 写回 `.moc3` 默认值。
#[derive(Debug, Default, serde::Deserialize)]
pub struct Live2dPatch {
    #[serde(default)]
    pub params: BTreeMap<String, f32>,
    #[serde(default)]
    pub parts: BTreeMap<String, f32>,
}

/// 按共享 TOML 契约更新独立 `.moc3` 或 `.l2d` 包内 `.moc3` 的参数与部件默认值。
pub(crate) fn patch_live2d_defaults(bytes: &[u8], is_l2d_package: bool, patch_toml: &[u8]) -> Result<Vec<u8>> {
    let text = std::str::from_utf8(patch_toml).context(tr!("Live2D 补丁不是合法的 UTF-8 文本", "Live2D patch is not valid UTF-8"))?;
    let patch: Live2dPatch = toml::from_str(text).context(tr!("无法解析 Live2D 补丁 TOML", "cannot parse Live2D patch TOML"))?;
    if !is_l2d_package {
        return patch_moc3_defaults(bytes, &patch);
    }
    let pkg = Package::open(bytes.to_vec())?;
    let moc_name = pkg
        .names()
        .find(|n| n.to_ascii_lowercase().ends_with(".moc3"))
        .context(tr!("Live2D 包内没有 .moc3 文件", "the Live2D package has no .moc3 file"))?
        .to_owned();
    let orig_moc = pkg.read(&moc_name)?;
    let patched_moc = patch_moc3_defaults(&orig_moc, &patch)?;
    if patched_moc == orig_moc {
        return Ok(bytes.to_vec());
    }
    pkg.rebuild(&BTreeMap::from([(moc_name, patched_moc)]))
}

fn patch_moc3_defaults(moc3_bytes: &[u8], patch: &Live2dPatch) -> Result<Vec<u8>> {
    use vnab_model::live2d::moc3::Moc3;
    use vnab_model::live2d::raw::{Column, Raw};

    let mut raw = Raw::parse(moc3_bytes)?;
    if !patch.params.is_empty() {
        let param_ids: Vec<String> = raw.ids(50)?.to_vec();
        let col = raw.columns.get_mut(53).and_then(Option::as_mut).context(tr!("MOC3 缺少参数默认值段", "MOC3 missing parameter defaults section"))?;
        let Column::Float(defaults) = col else {
            anyhow::bail!("{}", tr!("MOC3 参数默认值段类型不对", "MOC3 parameter defaults section has wrong type"));
        };
        for (id, &val) in &patch.params {
            anyhow::ensure!(val.is_finite(), "{}", trf!("参数 {id} 的值不是有限浮点数", "value for parameter {id} is not finite"));
            if let Some(idx) = param_ids.iter().position(|x| x == id)
                && let Some(slot) = defaults.get_mut(idx)
            {
                *slot = val;
            }
        }
    }
    if !patch.parts.is_empty() {
        let part_ids: Vec<String> = raw.ids(3)?.to_vec();
        let col = raw.columns.get_mut(7).and_then(Option::as_mut).context(tr!("MOC3 缺少部件可见性段", "MOC3 missing part visibility section"))?;
        let Column::Int(visible) = col else {
            anyhow::bail!("{}", tr!("MOC3 部件可见性段类型不对", "MOC3 part visibility section has wrong type"));
        };
        for (id, &val) in &patch.parts {
            anyhow::ensure!(val.is_finite(), "{}", trf!("部件 {id} 的值不是有限浮点数", "value for part {id} is not finite"));
            if let Some(idx) = part_ids.iter().position(|x| x == id)
                && let Some(slot) = visible.get_mut(idx)
            {
                *slot = i32::from(val > 0.0);
            }
        }
    }
    Moc3::from_raw(&raw)?;
    raw.write()
}

fn export(game: &Game, arcs: &[String], only: &[String], task: &Task) -> Result<()> {
    let (mut archives, mut total) = (0, 0);
    let picked = game.pick(arcs)?;
    let live = super::live(arcs, only);
    super::check_only(game, &picked, only, live)?;
    for a in picked {
        task.check()?;
        let arc = game.archive(a)?;
        let list = models(game, a, only, live)?;
        if list.is_empty() || !super::readable(arc, task)? {
            continue;
        }
        let key = game.key(arc);
        task.stage(&arc.name(), list.len() as u64);
        let done: Vec<Option<()>> = list
            .into_par_iter()
            .map(|i| {
                let name = arc.entry(i).map(|e| e.name.clone()).unwrap_or_default();
                let r = task.each(&name, || -> Result<()> {
                    if is_moc3(&name) {
                        let toml = work::export_moc3_toml(&arc.read(i)?)?;
                        let rel = moc3_toml_rel(&key, &name)?;
                        let dst = workplace::join_rel(&Text::Model.txt().under(&game.work), rel)?;
                        fsx::write(&dst, toml.as_bytes())?;
                    } else {
                        work::export(&game.work, &Member::new(&key, &name), arc.read(i)?)?;
                    }
                    Ok(())
                });
                task.advance(1);
                r
            })
            .collect::<Result<_, _>>()?;
        let ok = done.iter().flatten().count();
        super::end_archive(game, arc, task, Cat::Export, &super::out_dir(game, Text::Model.txt(), arc), ok, MODELS);
        archives += usize::from(ok > 0);
        total += ok;
    }
    super::put_total(task, Line::ok(Cat::Export, super::archives_and(archives, total, MODELS)));
    task.summary()
}

fn import(game: &Game, arcs: &[String], task: &Task) -> Result<()> {
    let bases = game.bases();
    let mut changes: BTreeMap<usize, BTreeMap<usize, Vec<u8>>> = BTreeMap::new();
    let mut seen = 0;
    for a in game.pick(arcs)? {
        task.check()?;
        let arc = game.archive(a)?;
        let key = game.key(arc);
        let mut pkg_list = Vec::new();
        let mut moc_list = Vec::new();
        for i in models(game, a, &[], false)? {
            let name = arc.entry(i)?.name.clone();
            if is_moc3(&name) {
                let rel = moc3_toml_rel(&key, &name)?;
                let txt = workplace::join_rel(&Text::Model.txt().under(&game.work), &rel)?;
                let wk = workplace::join_rel(&Text::Model.wk().under(&game.work), &rel)?;
                if txt.is_file() || wk.is_file() {
                    moc_list.push((i, name, rel));
                }
            } else {
                let m = Member::new(&key, &name);
                if m.exported(&game.work)? {
                    pkg_list.push((i, name, m));
                }
            }
        }
        let total_here = pkg_list.len() + moc_list.len();
        if total_here == 0 || !super::readable(arc, task)? {
            continue;
        }
        seen += total_here;
        task.stage(&arc.name(), total_here as u64);
        for (i, name, m) in pkg_list {
            let r = task.each(&name, || -> Result<Option<Vec<u8>>> {
                let original = arc.read(i)?;
                // 贴图在 pic\new 里换过的，以那个包为底。
                let base = workplace::localized(&game.work, &key, &name)?.unwrap_or_else(|| original.clone());
                match work::import(&game.work, &m, &original, base, task)? {
                    Built::Same => Ok(None),
                    Built::Changed { bytes, files, notes } => {
                        if !notes.is_empty() {
                            task.warn_list(
                                Cat::Note,
                                trf!(
                                    "{name}：Meta 里的计数和内容不一致，照工作稿写",
                                    "{name}: counts in Meta differ from the content; written as in the working copy"
                                ),
                                &notes,
                            );
                        }
                        task.put(Line::ok(Cat::Build, name.clone()).to(&m.out(&game.work)?, &bases).value(super::qty(files.len(), "文件", "files")));
                        Ok(Some(bytes))
                    }
                }
            })?;
            task.advance(1);
            if let Some(Some(b)) = r {
                changes.entry(a).or_default().insert(i, b);
            }
        }
        for (i, name, rel) in moc_list {
            let r = task.each(&name, || -> Result<Option<Vec<u8>>> {
                let original = arc.read(i)?;
                let wk_file = workplace::wk_file(&game.work, Text::Model, &rel, task)?;
                let text = fsx::read_text(&wk_file)?;
                let built = work::import_moc3_toml(&text)?;
                if built == original {
                    return Ok(None);
                }
                let out_path = Member::new(&key, &name).out(&game.work)?;
                fsx::write(&out_path, &built)?;
                task.put(Line::ok(Cat::Build, name.clone()).to(&out_path, &bases));
                Ok(Some(built))
            })?;
            task.advance(1);
            if let Some(Some(b)) = r {
                changes.entry(a).or_default().insert(i, b);
            }
        }
        task.end_quiet();
    }
    anyhow::ensure!(
        seen > 0,
        "{}",
        trf!(
            "{} 和 {} 里都没有模型，先运行 l2d export",
            "neither {} nor {} has a model; run l2d export first",
            Text::Model.txt().rel(),
            Text::Model.wk().rel()
        )
    );
    if !task.errors().is_empty() {
        task.error(Cat::Build, super::write_aborted(task.errors().len()));
        return task.summary();
    }
    let done = super::repack_all(game, changes.into_iter().collect(), task)?;
    if done.archives == 0 && task.errors().is_empty() {
        task.info(Cat::Skip, tr!("工作稿与原模型一致，无变更", "working copy matches originals; unchanged"));
    }
    done.total(task, Cat::Pack);
    task.summary()
}

/// 找一个 Live2D 包：(封包, 成员, 名字, 内容)。
fn open(game: &Game, member: &str, arc: Option<&str>) -> Result<(usize, String, Package)> {
    let (a, i) = super::pic::locate(game, member, arc)?;
    let archive = game.archive(a)?;
    let name = archive.entry(i)?.name.clone();
    anyhow::ensure!(is_package(&name), "{}", trf!("{name} 不是 Live2D 的包（.l2d）", "{name} is not a Live2D package (.l2d)"));
    let p = Package::open(archive.read(i)?).with_context(|| name.clone())?;
    Ok((a, name, p))
}

fn info(game: &Game, member: &str, arc: Option<&str>, task: &Task) -> Result<()> {
    let (_, name, p) = open(game, member, arc)?;
    let (kv, files) = work::info(&p, &name)?;
    task.put(kv);
    let n = files.rows.len();
    task.put(Group::new(Line::info(Cat::List, tr!("包内文件", "Package files")).value(super::qty(n, "文件", "files"))).all().open().with(files));
    Ok(())
}

fn show_flow(game: &Game, member: &str, arc: Option<&str>, param: Option<&str>, task: &Task) -> Result<()> {
    let (a, name, p) = open(game, member, arc)?;
    let f = flow::of_package(&p).with_context(|| name.clone())?;
    let m = Member::new(game.key(game.archive(a)?), &name);
    let file = m.flow(&game.work)?;
    fsx::write(&file, f.to_toml().as_bytes())?;
    let table = work::flow_table(&f, param)?;
    let head = match param {
        Some(id) => Line::info(Cat::List, trf!("{name}：参数 {id} 影响对象", "{name}: targets of parameter {id}")),
        None => Line::info(Cat::List, trf!("{name}：参数影响对象", "{name}: parameter targets")).value(super::qty(f.parameters.len(), "参数", "parameters")),
    };
    task.put(Group::new(head).all().open().with(table));
    task.put(Line::ok(Cat::Export, tr!("信息流", "Information flow")).to(&file, &game.bases()));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use vnab_model::live2d::package;

    /// 样本：每个 Live2D 包的 moc3、JSON 导出成 TOML 再编回都逐字节一样，整个包重新打包也一样；信息流都算得出。
    #[test]
    #[ignore = "需要样本游戏"]
    fn samples_round_trip() {
        let mut n = 0;
        for root in crate::samples::games() {
            let Ok(g) = Game::open(Some(root.clone()), None) else { continue };
            for (a, i) in g.members().into_values() {
                let arc = g.archive(a).unwrap();
                let name = arc.entries[i].name.clone();
                if !is_package(&name) {
                    continue;
                }
                let b = arc.read(i).unwrap();
                let p = Package::open(b.clone()).unwrap_or_else(|e| panic!("{name}: {e:#}"));
                let mut same = BTreeMap::new();
                for f in p.names().map(str::to_owned).collect::<Vec<_>>() {
                    let orig = p.read(&f).unwrap();
                    if let Some(t) = package::to_text(&f, &orig).unwrap_or_else(|e| panic!("{name} {f}: {e:#}")) {
                        let back = package::from_text(&f, &t).unwrap_or_else(|e| panic!("{name} {f}: {e:#}"));
                        assert!(back == orig, "{name} {f}");
                        same.insert(f, back);
                    }
                }
                assert!(p.rebuild(&same).unwrap() == b, "{name}");
                flow::of_package(&p).unwrap_or_else(|e| panic!("{name}: {e:#}"));
                n += 1;
            }
        }
        println!("{n} 个包");
        assert!(n > 0);
    }

    /// 样本：命令走一遍。不改：不回封；改了参数的范围：编回的包里只有 moc3 变了，回封到 archive\out。
    #[test]
    #[ignore = "需要样本游戏"]
    fn commands_on_a_sample() {
        let root =
            crate::samples::games().into_iter().find(|r| Game::open(Some(r.clone()), None).is_ok_and(|g| g.members().keys().any(|k| is_package(k)))).unwrap();
        let g = Game::open(Some(root.clone()), None).unwrap();
        let (a, i) = g.members().into_iter().filter(|(k, _)| is_package(k)).map(|x| x.1).min_by_key(|(a, i)| g.archive(*a).unwrap().entries[*i].size).unwrap();
        let arc = g.archive(a).unwrap();
        let name = arc.entries[i].name.clone();
        let t = crate::samples::TempDir::new("l2d");
        let run = |args: &[&str]| {
            let mut v = vec!["-g".to_owned(), root.display().to_string(), "-w".to_owned(), t.0.display().to_string()];
            v.extend(args.iter().map(|s| (*s).to_owned()));
            crate::cmd::run(&v, &Task::silent()).unwrap_or_else(|e| panic!("{args:?}: {e:#}"));
        };
        let arcp = arc.path.display().to_string();
        run(&["l2d", "export", &arcp, "--only", &name]);
        run(&["l2d", "info", &name, "--arc", &arcp]);
        run(&["l2d", "flow", &name, "--arc", &arcp]);
        let m = Member::new(g.key(arc), &name);
        assert!(m.flow(&t.0).unwrap().is_file() && m.unpack(&t.0).unwrap().is_dir());
        run(&["l2d", "import", &arcp]);
        let out = workplace::ARCHIVE_OUT.under(&t.0).join(g.rel(&arc.path));
        assert!(!out.exists(), "nothing changed, nothing repacked");
        // 改 wk 里 moc3 的第一个参数的最大值。
        let wk = m.wk(&t.0).unwrap();
        let moc = workplace::files_under(&wk).unwrap().into_iter().find(|p| p.to_string_lossy().ends_with(".moc3.toml")).unwrap();
        let text = std::fs::read_to_string(wk.join(&moc)).unwrap();
        let at = text.find("\nmax = ").unwrap();
        let end = at + 1 + text[at + 1..].find('\n').unwrap();
        std::fs::write(wk.join(&moc), format!("{}\nmax = 123.5{}", &text[..at], &text[end..])).unwrap();
        run(&["l2d", "import", &arcp]);
        assert!(out.is_file());
        let built = Package::open(std::fs::read(m.out(&t.0).unwrap()).unwrap()).unwrap();
        let orig = Package::open(arc.read(i).unwrap()).unwrap();
        let changed: Vec<&str> = orig.names().filter(|f| built.read(f).unwrap() != orig.read(f).unwrap()).collect();
        assert_eq!(changed.len(), 1);
        assert!(changed[0].ends_with(".moc3"));
        let moc = vnab_model::live2d::moc3::Moc3::parse(&built.read(changed[0]).unwrap()).unwrap();
        assert!(moc.parameters.max.contains(&123.5));
    }
}
