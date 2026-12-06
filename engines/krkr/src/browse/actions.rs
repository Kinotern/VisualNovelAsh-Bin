//! ABI 11 单项导出 / 导入 / 内存直写（`export_actions`、`export_item`、`import_actions`、`import_item`、`write_item`）。
//!
//! 所有封包内写回统一经 [`crate::cmd::repack_all_ops`] 走增量原子回封到 `workplace\archive\out\`；
//! 散落存档直写经 [`vnab_kit::incremental::atomic_write`] 写入 `workplace\save\out\<相对路径>`；
//! 其余游戏根目录散文件直写写入 `workplace\archive\out\<相对路径>`，绝不修改游戏根目录。

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use anyhow::{Context, Result, bail, ensure};
use vnab_core::Task;
use vnab_core::browse::{EngineSettings, ExportAction, ImportAction, Item, ItemKind, Loc, Media, Produces, action_id, words};
use vnab_core::workplace::{self, ARCHIVE_OUT};
use vnab_model::live2d::package::{self as l2d_pkg, FileKind as L2dFileKind, Package as L2dPackage};

use crate::cmd::{self, ArchiveOps};
use crate::emote;
use crate::fsx;
use crate::game::{self, Game};
use crate::images;
use crate::ops::{self, Kind};
use crate::pimg;
use crate::pimg_io;
use crate::xp3::{self, Archive};

use super::tree::{self, KrkrLoc};

const IMPORT_EMOTE: &str = "import_emote";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MemberFlavor {
    Pimg,
    Dpak,
    Emote,
    L2d,
    Moc3,
    StaticImage,
    Other,
}

fn is_missing(item: &Item) -> bool {
    item.tag.origin.as_ref().is_some_and(|o| o.missing)
}

fn is_container(item: &Item) -> bool {
    matches!(item.kind, ItemKind::Dir | ItemKind::Archive | ItemKind::Group)
}

fn resolve_member(g: &Game, loc: &Loc) -> Option<(usize, usize, String)> {
    match loc.engine::<KrkrLoc>()? {
        KrkrLoc::Entry { arc, index, member, .. } | KrkrLoc::Dpak { arc, index, member, .. } => Some((g.index_of(&arc.path)?, *index, member.clone())),
        KrkrLoc::Package { arc, index, member, dir, .. } if dir.is_empty() => Some((g.index_of(&arc.path)?, *index, member.clone())),
        _ => None,
    }
}

fn is_loose_root_file(g: &Game, loc: &Loc) -> Option<std::path::PathBuf> {
    let Loc::Path(p) = loc else { return None };
    if !p.is_file() || !p.starts_with(&g.root) || p.starts_with(&g.work) || xp3::is_xp3(p) || tree::media_of(&game::file_name(p)) == Media::Binary {
        return None;
    }
    Some(p.clone())
}

fn member_flavor(g: &Game, a: usize, i: usize, member: &str) -> MemberFlavor {
    let ext = game::ext_of(member);
    if cmd::l2d::is_package(member) {
        return MemberFlavor::L2d;
    }
    if cmd::l2d::is_moc3(member) {
        return MemberFlavor::Moc3;
    }
    let Ok(arc) = g.archive(a) else { return MemberFlavor::Other };
    let Ok(head) = arc.head(i, 64) else { return MemberFlavor::Other };
    match ops::detect_member(member, &head) {
        Kind::Image(_) => MemberFlavor::StaticImage,
        Kind::Psb => match ext.as_str() {
            "pimg" => MemberFlavor::Pimg,
            "dpak" => MemberFlavor::Dpak,
            "mtn" => MemberFlavor::Emote,
            "scn" => MemberFlavor::Other,
            _ => {
                let Ok(bytes) = arc.read(i) else { return MemberFlavor::Other };
                let Ok(psb) = g.parse_psb(&bytes) else { return MemberFlavor::Other };
                if pimg::is_pimg(&psb) {
                    MemberFlavor::Pimg
                } else if emote::is_motion(&psb) {
                    MemberFlavor::Emote
                } else if crate::scn::is_scn(&psb) {
                    MemberFlavor::Other
                } else if psb.root.dict().unwrap_or_default().iter().any(|(_, v)| psb.resource(v).is_some_and(|b| images::detect(b).is_some())) {
                    MemberFlavor::Dpak
                } else {
                    MemberFlavor::Other
                }
            }
        },
        _ => MemberFlavor::Other,
    }
}

/// 读取成员最新有效字节：若 `archive\out\<封包>` 已存在且有效，优先从其中读取以支持同会话连续写回叠加。
fn read_latest_member(g: &Game, a: usize, i: usize) -> Result<Vec<u8>> {
    let orig_arc = g.archive(a)?;
    let out = cmd::out_archive(g, orig_arc);
    let base_path = vnab_kit::incremental::base_archive(&orig_arc.path, &out, |p| Ok(Archive::open(p, &g.filters).is_ok_and(|b| b.scheme.is_some())))?;
    if base_path == orig_arc.path {
        return orig_arc.read(i);
    }
    let mut base_arc = Archive::open(&base_path, &g.filters)?;
    base_arc.rename(&g.names);
    let e = orig_arc.entry(i)?;
    let data = if let Some(bi) = base_arc.find(&e.name).or_else(|| base_arc.find(&e.raw_name)) { base_arc.read(bi)? } else { orig_arc.read(i)? };
    drop(base_arc);
    Ok(data)
}

fn stem_of(leaf: &str) -> String {
    leaf.rsplit_once('.').map_or(leaf, |x| x.0).to_owned()
}

pub fn export_actions(g: &Game, item: &Item, _settings: &EngineSettings) -> Vec<ExportAction> {
    if is_missing(item) {
        return Vec::new();
    }
    if let Some((a, i, member)) = resolve_member(g, &item.loc) {
        let leaf = game::leaf_of(&member).to_owned();
        let stem = stem_of(&leaf);
        let mut out = Vec::new();
        match member_flavor(g, a, i, &member) {
            MemberFlavor::Pimg => {
                out.push(
                    ExportAction::canonical(action_id::EXPORT_EDITABLE, words::export_layers_dir(), stem.clone())
                        .note("layers.toml + PNG")
                        .dir()
                        .produces(Produces::Png),
                );
                out.push(ExportAction::canonical(action_id::EXPORT_PSD, words::export_psd(), format!("{stem}.psd")).note(".psd").produces(Produces::Png));
            }
            MemberFlavor::Dpak => {
                out.push(
                    ExportAction::canonical(action_id::EXPORT_EDITABLE, words::export_diff_dir(), stem.clone())
                        .note("diff.toml + PNG")
                        .dir()
                        .produces(Produces::Png),
                );
                out.push(
                    ExportAction::secondary(action_id::EXPORT_DIFF_MERGED, words::export_diff_merged_dir(), format!("{stem}_merged"))
                        .note("diff.toml + PNG")
                        .dir()
                        .produces(Produces::Png),
                );
            }
            MemberFlavor::Emote => {
                out.push(
                    ExportAction::canonical(action_id::EXPORT_EDITABLE, tr!("导出 E-mote 贴图目录…", "Export E-mote textures folder…"), stem)
                        .note("PNG")
                        .dir()
                        .produces(Produces::Png),
                );
            }
            MemberFlavor::L2d => {
                out.push(
                    ExportAction::canonical(action_id::EXPORT_PROJECT, words::export_live2d_project(), stem)
                        .note(tr!("TOML + 贴图", "TOML + textures"))
                        .dir()
                        .produces(Produces::Png),
                );
            }
            MemberFlavor::Moc3 => {
                out.push(
                    ExportAction::canonical(action_id::EXPORT_EDITABLE, words::export_moc3_toml(), format!("{leaf}.toml"))
                        .note(".moc3.toml")
                        .produces(Produces::Text),
                );
            }
            MemberFlavor::StaticImage => {
                out.push(ExportAction::canonical(action_id::EXPORT_EDITABLE, words::export_png_as(), format!("{stem}.png")).produces(Produces::Png));
            }
            MemberFlavor::Other => {}
        }
        if !is_container(item) && item.tag.media != Media::Binary {
            out.push(ExportAction::raw(leaf));
        }
        return out;
    }
    if let Loc::Path(p) = &item.loc
        && item.kind == ItemKind::File
        && item.tag.media != Media::Binary
        && super::is_loose_save(g, p)
    {
        return vec![ExportAction::raw(game::file_name(p))];
    }
    if let Some(p) = is_loose_root_file(g, &item.loc)
        && item.kind == ItemKind::File
        && item.tag.media != Media::Binary
    {
        return vec![ExportAction::raw(game::file_name(&p))];
    }
    Vec::new()
}

pub fn import_actions(g: &Game, item: &Item, _settings: &EngineSettings) -> Vec<ImportAction> {
    if is_missing(item) {
        return Vec::new();
    }
    let note = words::into_archive_out_inc();
    if let Some((a, i, member)) = resolve_member(g, &item.loc) {
        let can_edit_tree = g.archive(a).is_ok_and(|arc| !arc.is_hxv4());
        let mut out = Vec::new();
        match member_flavor(g, a, i, &member) {
            MemberFlavor::Pimg => {
                out.push(ImportAction::replace(action_id::IMPORT_LAYERS, words::import_layers_dir(), note.clone()).dir());
                out.push(ImportAction::replace(action_id::IMPORT_PSD, words::import_psd(), note.clone()).extensions(["psd"]));
            }
            MemberFlavor::Dpak => {
                out.push(ImportAction::replace(action_id::IMPORT_DIFF, words::import_diff_dir(), note.clone()).dir());
            }
            MemberFlavor::Emote => {
                out.push(ImportAction::replace(IMPORT_EMOTE, tr!("导入 E-mote 贴图目录…", "Import E-mote textures folder…"), note.clone()).dir());
            }
            MemberFlavor::L2d => {
                out.push(ImportAction::replace(action_id::IMPORT_PROJECT, words::import_live2d_project(), note.clone()).dir());
            }
            MemberFlavor::Moc3 => {
                out.push(ImportAction::replace(action_id::IMPORT_MOC3, words::import_moc3_toml(), note.clone()).extensions(["toml"]));
            }
            MemberFlavor::StaticImage => {
                out.push(
                    ImportAction::replace(action_id::REPLACE_IMAGE, words::replace_image(), note.clone())
                        .extensions(["png", "jpg", "jpeg", "bmp", "webp", "tlg"]),
                );
            }
            MemberFlavor::Other => {}
        }
        if item.tag.media != Media::Binary {
            out.push(ImportAction::replace_raw(note.clone()));
        }
        if can_edit_tree {
            out.push(ImportAction::delete(note));
        }
        return out;
    }
    if let Loc::Path(p) = &item.loc
        && xp3::is_xp3(p)
        && let Some(a) = g.index_of(p)
        && g.archive(a).is_ok_and(|arc| !arc.is_hxv4())
    {
        return vec![ImportAction::add(words::add_member(), note)];
    }
    if let Some(KrkrLoc::Vfs { dir, .. }) = item.loc.engine::<KrkrLoc>()
        && let Some((a, "")) = g.vfs_archive_of(dir)
        && g.archive(a).is_ok_and(|arc| !arc.is_hxv4())
    {
        return vec![ImportAction::add(words::add_member(), note)];
    }
    if let Loc::Path(p) = &item.loc
        && item.kind == ItemKind::File
        && item.tag.media != Media::Binary
        && super::is_loose_save(g, p)
    {
        return vec![ImportAction::replace_raw(words::into_save_out())];
    }
    if is_loose_root_file(g, &item.loc).is_some() && item.kind == ItemKind::File && item.tag.media != Media::Binary {
        return vec![ImportAction::replace_raw(words::into_archive_out_dir())];
    }
    Vec::new()
}

fn export_l2d_project(bytes: Vec<u8>, dest: &Path) -> Result<()> {
    let pkg = L2dPackage::open(bytes)?;
    fsx::create_dir(dest)?;
    for name in pkg.names() {
        let raw = pkg.read(name)?;
        match l2d_pkg::FileKind::of(name)? {
            L2dFileKind::Moc3 | L2dFileKind::Json(_) => {
                if let Some(toml_text) = l2d_pkg::to_text(name, &raw)? {
                    let out = workplace::join_member(dest, &l2d_pkg::text_name(name))?;
                    fsx::write(&out, toml_text.as_bytes())?;
                }
            }
            L2dFileKind::Texture => {
                let stem = name.rsplit_once('.').map_or(name, |x| x.0);
                let out = workplace::join_member(dest, &format!("{stem}.png"))?;
                let img = images::decode(&raw)?;
                fsx::write(&out, &images::to_png(&img)?)?;
            }
            L2dFileKind::Other => {
                let out = workplace::join_member(dest, name)?;
                fsx::write(&out, &raw)?;
            }
        }
    }
    Ok(())
}

fn import_l2d_project(orig_bytes: Vec<u8>, src: &Path) -> Result<Vec<u8>> {
    ensure!(src.is_dir(), "{}", trf!("{} 不是目录", "{} is not a directory", src.display()));
    let pkg = L2dPackage::open(orig_bytes)?;
    let orig_names: BTreeSet<String> = pkg.names().map(str::to_owned).collect();
    let tex_by_stem: BTreeMap<String, String> = pkg
        .names()
        .filter(|n| L2dFileKind::of(n).is_ok_and(|k| k == L2dFileKind::Texture))
        .map(|n| (n.rsplit_once('.').map_or(n, |x| x.0).to_lowercase(), n.to_owned()))
        .collect();

    let mut replace: BTreeMap<String, Vec<u8>> = BTreeMap::new();
    let mut add: BTreeMap<String, Vec<u8>> = BTreeMap::new();
    let mut seen: BTreeSet<String> = BTreeSet::new();

    for rel in workplace::files_under(src)? {
        let rel_slash = rel.to_string_lossy().replace('\\', "/");
        let full = src.join(&rel);
        if let Some(target) = l2d_pkg::file_of_text(&rel_slash) {
            let text = fsx::read_text(&full)?;
            let built = l2d_pkg::from_text(target, &text)?;
            seen.insert(target.to_owned());
            if orig_names.contains(target) {
                if built != pkg.read(target)? {
                    replace.insert(target.to_owned(), built);
                }
            } else {
                add.insert(target.to_owned(), built);
            }
        } else if let Some(stem) = rel_slash.strip_suffix(".png").or_else(|| rel_slash.strip_suffix(".PNG"))
            && let Some(orig_tex) = tex_by_stem.get(&stem.to_lowercase())
        {
            seen.insert(orig_tex.clone());
            let new_img = images::decode(&fsx::read(&full)?)?;
            let orig_raw = pkg.read(orig_tex)?;
            if images::decode(&orig_raw)? != new_img {
                let encoded = images::encode_like(&new_img, &orig_raw)?;
                replace.insert(orig_tex.clone(), encoded);
            }
        } else {
            let raw = fsx::read(&full)?;
            seen.insert(rel_slash.clone());
            if orig_names.contains(&rel_slash) {
                if raw != pkg.read(&rel_slash)? {
                    replace.insert(rel_slash, raw);
                }
            } else {
                add.insert(rel_slash, raw);
            }
        }
    }

    let remove: BTreeSet<String> = orig_names.into_iter().filter(|n| !seen.contains(n)).collect();
    if replace.is_empty() && add.is_empty() && remove.is_empty() {
        return Ok(pkg.bytes);
    }
    pkg.rebuild_with_ops(&replace, &add, &remove)
}

pub fn export_item(g: &Game, loc: &Loc, action: &str, dest: &Path, _settings: &EngineSettings, _task: &Task) -> Result<String> {
    if let Some((a, i, member)) = resolve_member(g, loc) {
        let bytes = read_latest_member(g, a, i)?;
        match action {
            action_id::EXPORT_RAW => {
                fsx::write(dest, &bytes)?;
            }
            action_id::EXPORT_EDITABLE => match member_flavor(g, a, i, &member) {
                MemberFlavor::Pimg => {
                    let psb = g.parse_psb(&bytes)?;
                    pimg_io::export_layers_dir(&psb, dest)?;
                }
                MemberFlavor::Dpak => {
                    pimg_io::export_dpak_dir(g, a, i, dest, false)?;
                }
                MemberFlavor::Emote => {
                    let psb = g.parse_psb(&bytes)?;
                    let model = emote::Model::open(&psb)?;
                    fsx::create_dir(dest)?;
                    for icon in &model.icons {
                        let t = icon.decode(&psb)?;
                        let png = images::to_png(&images::Image { width: t.width, height: t.height, rgba: t.rgba })?;
                        fsx::write(&cmd::member_path(dest, &format!("{}.png", icon.name))?, &png)?;
                    }
                }
                MemberFlavor::Moc3 => {
                    let toml_text = vnab_model::live2d::work::export_moc3_toml(&bytes)?;
                    fsx::write(dest, toml_text.as_bytes())?;
                }
                MemberFlavor::StaticImage => {
                    let png = if images::detect(&bytes) == Some(images::Format::Png) { bytes } else { images::to_png(&images::decode(&bytes)?)? };
                    fsx::write(dest, &png)?;
                }
                _ => bail!("{}", trf!("不支持对该项执行导出动作 {action}", "export action {action} is not supported for this item")),
            },
            action_id::EXPORT_PSD => {
                let psb = g.parse_psb(&bytes)?;
                pimg_io::export_psd(&psb, dest)?;
            }
            action_id::EXPORT_DIFF_MERGED => {
                pimg_io::export_dpak_dir(g, a, i, dest, true)?;
            }
            action_id::EXPORT_PROJECT => {
                export_l2d_project(bytes, dest)?;
            }
            _ => bail!("{}", trf!("未知导出动作：{action}", "unknown export action: {action}")),
        }
        return Ok(member);
    }
    if let Loc::Path(p) = loc
        && action == action_id::EXPORT_RAW
        && (super::is_loose_save(g, p) || is_loose_root_file(g, loc).is_some())
    {
        fsx::write(dest, &fsx::read(p)?)?;
        return Ok(vnab_core::log::path(p, &g.bases()));
    }
    bail!("{}", trf!("此项不支持导出动作 {action}", "this item does not support export action {action}"))
}

fn finish_repack(g: &Game, a: usize, ops: ArchiveOps, verb: &str, label: &str, task: &Task) -> Result<String> {
    let arc = g.archive(a)?;
    let done = cmd::repack_all_ops_quiet(g, vec![(a, ops)], task)?;
    task.summary()?;
    let out = vnab_core::log::path(&cmd::out_archive(g, arc), &g.bases());
    Ok(if done.archives == 0 { trf!("{label} 无变更", "{label} unchanged") } else { format!("{verb} {label} → {out}") })
}

fn write_loose_out(g: &Game, p: &Path, bytes: &[u8]) -> Result<String> {
    let rel = p.strip_prefix(&g.root).with_context(|| trf!("{} 不在游戏目录内", "{} is outside the game directory", p.display()))?;
    let out = workplace::join_rel(&ARCHIVE_OUT.under(&g.work), rel)?;
    vnab_kit::incremental::atomic_write(&out, |tmp| fsx::write(tmp, bytes))?;
    Ok(format!("{} → {}", game::rel_slash(&g.root, p), vnab_core::log::path(&out, &g.bases())))
}

fn write_loose_save_out(g: &Game, p: &Path, bytes: &[u8]) -> Result<String> {
    let out = crate::save::out_of(g, p)?;
    vnab_kit::incremental::atomic_write(&out, |tmp| fsx::write(tmp, bytes))?;
    Ok(format!("{} → {}", vnab_core::log::path(p, &g.bases()), vnab_core::log::path(&out, &g.bases())))
}

pub fn import_item(g: &Game, loc: &Loc, action: &str, source: Option<&Path>, _settings: &EngineSettings, task: &Task) -> Result<String> {
    if let Some((a, i, member)) = resolve_member(g, loc) {
        if action == action_id::DELETE_MEMBER {
            let ops = ArchiveOps { remove: BTreeSet::from([i]), ..ArchiveOps::default() };
            return finish_repack(g, a, ops, tr!("删除", "Deleted"), &member, task);
        }
        let src = source.with_context(|| trf!("导入动作 {action} 需要提供源路径", "import action {action} requires a source path"))?;
        let old = read_latest_member(g, a, i)?;
        let rebuilt = match action {
            action_id::IMPORT_LAYERS => pimg_io::import_layers_dir(&old, src)?,
            action_id::IMPORT_PSD => pimg_io::import_psd(&old, src)?,
            action_id::IMPORT_DIFF => pimg_io::import_dpak_dir(g, &old, src)?,
            IMPORT_EMOTE => {
                ensure!(src.is_dir(), "{}", trf!("{} 不是目录", "{} is not a directory", src.display()));
                let mut psb = g.parse_psb(&old)?;
                let model = emote::Model::open(&psb)?;
                let mut by_file: BTreeMap<String, usize> = BTreeMap::new();
                for (idx, icon) in model.icons.iter().enumerate() {
                    let rel = cmd::member_path(Path::new(""), &format!("{}.png", icon.name))?;
                    by_file.insert(rel.to_string_lossy().to_lowercase(), idx);
                }
                let mut changed = false;
                for rel in workplace::files_under(src)? {
                    let idx = *by_file
                        .get(&rel.to_string_lossy().to_lowercase())
                        .with_context(|| trf!("{} 不匹配动作文件里的任何贴图", "{} matches no icon in the motion file", rel.display()))?;
                    let img = images::decode(&fsx::read(&src.join(&rel))?)?;
                    if model.icons[idx].encode_into(&mut psb, &img)? {
                        changed = true;
                    }
                }
                if changed { psb.build()? } else { old.clone() }
            }
            action_id::IMPORT_PROJECT => import_l2d_project(old.clone(), src)?,
            action_id::IMPORT_MOC3 => vnab_model::live2d::work::import_moc3_toml(&fsx::read_text(src)?)?,
            action_id::REPLACE_IMAGE => {
                let img = images::decode(&fsx::read(src)?)?;
                images::encode_like(&img, &old)?
            }
            action_id::REPLACE_RAW => fsx::read(src)?,
            _ => bail!("{}", trf!("未知导入动作：{action}", "unknown import action: {action}")),
        };
        if rebuilt == old {
            return Ok(trf!("{member} 无变更", "{member} unchanged"));
        }
        let ops = ArchiveOps { changes: BTreeMap::from([(i, rebuilt)]), ..ArchiveOps::default() };
        return finish_repack(g, a, ops, tr!("替换", "Replaced"), &member, task);
    }

    if let Loc::Path(p) = loc
        && xp3::is_xp3(p)
        && action == action_id::ADD_MEMBER
    {
        let a = g.index_of(p).with_context(|| trf!("游戏里没有封包 {}", "the game has no archive {}", p.display()))?;
        let src = source.context(tr!("添加成员需要提供源文件", "adding a member requires a source file"))?;
        ensure!(src.is_file(), "{}", trf!("{} 不是文件", "{} is not a file", src.display()));
        let name = game::file_name(src);
        let bytes = fsx::read(src)?;
        let ops = ArchiveOps { add: vec![(name.clone(), bytes)], ..ArchiveOps::default() };
        return finish_repack(g, a, ops, tr!("新增", "Added"), &name, task);
    }

    if let Some(KrkrLoc::Vfs { dir, .. }) = loc.engine::<KrkrLoc>()
        && action == action_id::ADD_MEMBER
        && let Some((a, "")) = g.vfs_archive_of(dir)
    {
        let src = source.context(tr!("添加成员需要提供源文件", "adding a member requires a source file"))?;
        ensure!(src.is_file(), "{}", trf!("{} 不是文件", "{} is not a file", src.display()));
        let name = game::file_name(src);
        let bytes = fsx::read(src)?;
        let ops = ArchiveOps { add: vec![(name.clone(), bytes)], ..ArchiveOps::default() };
        return finish_repack(g, a, ops, tr!("新增", "Added"), &name, task);
    }

    if let Loc::Path(p) = loc
        && action == action_id::REPLACE_RAW
        && super::is_loose_save(g, p)
    {
        let src = source.context(tr!("替换文件需要提供源路径", "replacing a file requires a source path"))?;
        return write_loose_save_out(g, p, &fsx::read(src)?);
    }

    if let Some(p) = is_loose_root_file(g, loc)
        && action == action_id::REPLACE_RAW
    {
        let src = source.context(tr!("替换文件需要提供源路径", "replacing a file requires a source path"))?;
        return write_loose_out(g, &p, &fsx::read(src)?);
    }

    bail!("{}", trf!("此项不支持导入动作 {action}", "this item does not support import action {action}"))
}

pub fn write_item(g: &Game, loc: &Loc, action: &str, payload: &[u8], _settings: &EngineSettings, task: &Task) -> Result<String> {
    if let Some((a, i, member)) = resolve_member(g, loc) {
        let old = read_latest_member(g, a, i)?;
        let rebuilt = match action {
            action_id::WRITE_LAYERS => pimg_io::apply_layers_patch(&old, payload)?,
            action_id::WRITE_LIVE2D => {
                let is_l2d = cmd::l2d::is_package(&member);
                ensure!(is_l2d || cmd::l2d::is_moc3(&member), "{}", trf!("{member} 不是 Live2D 模型", "{member} is not a Live2D model"));
                cmd::l2d::patch_live2d_defaults(&old, is_l2d, payload)?
            }
            action_id::REPLACE_RAW => payload.to_vec(),
            _ => bail!("{}", trf!("未知写回动作：{action}", "unknown write action: {action}")),
        };
        if rebuilt == old {
            return Ok(trf!("{member} 无变更", "{member} unchanged"));
        }
        let ops = ArchiveOps { changes: BTreeMap::from([(i, rebuilt)]), ..ArchiveOps::default() };
        return finish_repack(g, a, ops, tr!("更新", "Updated"), &member, task);
    }
    if let Loc::Path(p) = loc
        && action == action_id::REPLACE_RAW
        && super::is_loose_save(g, p)
    {
        return write_loose_save_out(g, p, payload);
    }
    if let Some(p) = is_loose_root_file(g, loc)
        && action == action_id::REPLACE_RAW
    {
        return write_loose_out(g, &p, payload);
    }
    bail!("{}", trf!("此项不支持直接写回动作 {action}", "this item does not support direct write action {action}"))
}
