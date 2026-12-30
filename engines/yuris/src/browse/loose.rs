//! Read-only header preview for YPF containers and one-byte update placeholders.
use std::path::Path;
use std::sync::Arc;

use anyhow::{Context, Result};
use vnab_core::browse::{Body, Content, Loc, prop};

/// Match only the engine's normal archive directories, never a nested backup.
fn is_install_archive_path(root: &Path, path: &Path) -> bool {
    use std::path::Component::Normal;
    let Ok(rel) = path.strip_prefix(root) else { return false };
    let mut parts = rel.components();
    match (parts.next(), parts.next(), parts.next()) {
        (Some(Normal(_)), None, None) => true,
        (Some(Normal(dir)), Some(Normal(_)), None) => dir.eq_ignore_ascii_case(crate::game::PAC_DIR),
        _ => false,
    }
}

fn archive_scope(root: &Path, path: &Path) -> &'static str {
    if is_install_archive_path(root, path)
        && root.canonicalize().ok().zip(path.canonicalize().ok()).is_some_and(|(root, path)| is_install_archive_path(&root, &path))
    {
        tr!("当前安装", "Current installation")
    } else {
        tr!("独立来源（未并入当前安装）", "Separate source (not merged into the current installation)")
    }
}

pub(crate) fn archive_info(root: &Path, loc: &Loc, standalone: bool) -> Result<Option<Content>> {
    let Loc::Path(path) = loc else { return Ok(None) };
    let Some(head) = crate::game::ypf_prefix(path)? else { return Ok(None) };
    let mut bytes = Vec::new();
    let (info, notes, body) = if crate::ypf::is_ypf(&head) {
        let version = crate::io::u32_at(&head, 4).context("truncated YPF version")?;
        let count = crate::io::u32_at(&head, 8).context("truncated YPF entry count")?;
        let scope = if standalone { tr!("独立封包", "Standalone archive") } else { archive_scope(root, path) };
        let notes = vec![
            prop(tr!("来源", "Source"), path.display()),
            prop(tr!("资源范围", "Resource scope"), scope),
            prop(tr!("成员数（封包头）", "Entries (archive header)"), count),
        ];
        let body = match crate::ypf::Layout::of(version) {
            Ok(_) => Vec::new(),
            Err(e) => vec![e.to_string()],
        };
        (format!("YPF {version}"), notes, body)
    } else if crate::game::update_rank(path) != 0 && head == [1] {
        let notes = vec![
            prop(tr!("来源", "Source"), path.display()),
            prop(tr!("大小（字节）", "Size (bytes)"), head.len()),
            prop(tr!("原始字节（十六进制）", "Raw bytes (hex)"), "01"),
        ];
        let mut body = vec![
            tr!(
                "整个文件只有 1 字节（01），没有 YPF 文件头。这是占位文件，不是读取失败。",
                "The entire file is one byte (01) and has no YPF header. This is a placeholder, not a read failure."
            )
            .into(),
        ];
        body.extend(vnab_kit::preview::hex_dump(&head));
        bytes = head;
        (tr!("更新占位文件", "Update placeholder").into(), notes, body)
    } else {
        return Ok(None);
    };
    Ok(Some(Content {
        key: loc.cache_key(),
        name: loc.file_name(),
        bytes: Arc::new(bytes),
        info,
        notes,
        body: Body::Info(body),
        edit: None,
        merged: None,
        diff: None,
        inspect: None,
    }))
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;
    use crate::engine::YurisEngine;
    use anyhow::{Context, bail};
    use vnab_core::Task;
    use vnab_core::browse::{EngineSettings, ItemKind, Media, MovieSource};
    use vnab_core::engine::Engine;
    use vnab_media::video::{Decoder, Item as VideoItem, open_source};

    fn fake_ypf(version: u32) -> Vec<u8> {
        let mut header = b"YPF\0".to_vec();
        header.extend(version.to_le_bytes());
        header.extend(1u32.to_le_bytes());
        header.extend(32u32.to_le_bytes());
        header.resize(32, 0);
        header
    }

    #[test]
    fn disk_mode_distinguishes_video_real_archives_and_update_placeholders() -> Result<()> {
        let t = crate::samples::TempDir::new("loose-474");
        let pac = t.0.join("pac");
        let backup = t.0.join("补丁").join("步兵补丁");
        std::fs::create_dir_all(&pac)?;
        std::fs::create_dir_all(&backup)?;
        std::fs::write(pac.join("sn.ypf"), fake_ypf(474))?;
        std::fs::write(pac.join("cg.ypf"), fake_ypf(474))?;
        std::fs::write(backup.join("cg.ypf"), fake_ypf(290))?;
        std::fs::write(pac.join("update1.ypf"), [1])?;
        std::fs::write(pac.join("OP.ypf"), [0, 0, 1, 0xba])?;
        assert_eq!(super::super::tree::disk_file_type(&pac.join("OP.ypf"), "OP.ypf")?, (ItemKind::File, Media::Video));
        assert_eq!(super::super::tree::disk_file_type(&pac.join("sn.ypf"), "sn.ypf")?.0, ItemKind::Archive);
        assert_eq!(crate::game::archives(&t.0, None)?, [pac.join("cg.ypf"), pac.join("sn.ypf")]);
        let active = Loc::Path(pac.join("cg.ypf"));
        let replacement = Loc::Path(backup.join("cg.ypf"));
        let c = archive_info(&t.0, &active, false)?.context("active archive header")?;
        assert_eq!(c.info, "YPF 474");
        assert!(c.notes.contains(&prop(tr!("资源范围", "Resource scope"), tr!("当前安装", "Current installation"))));
        let c = archive_info(&t.0, &replacement, false)?.context("separate archive header")?;
        assert_eq!(c.info, "YPF 290");
        assert!(c.notes.contains(&prop(
            tr!("资源范围", "Resource scope"),
            tr!("独立来源（未并入当前安装）", "Separate source (not merged into the current installation)"),
        )));
        std::fs::copy(backup.join("cg.ypf"), pac.join("cg.ypf"))?;
        let c = archive_info(&t.0, &active, false)?.context("replacement archive header")?;
        assert_eq!(c.info, "YPF 290");
        assert!(c.notes.contains(&prop(tr!("资源范围", "Resource scope"), tr!("当前安装", "Current installation"))));
        assert!(archive_info(&t.0, &Loc::Path(pac.join("OP.ypf")), false)?.is_none());
        assert!(archive_info(&t.0, &Loc::Path(pac.join("update1.ypf")), false)?.is_some());
        Ok(())
    }

    #[test]
    fn real_update_expands_while_placeholder_shows_raw_byte() -> Result<()> {
        let fixture = crate::game::tests::make("update-preview");
        let pac = fixture.0.join("pac");
        let update_path = pac.join("update2.ypf");
        let placeholder = Loc::Path(pac.join("update3.ypf"));
        crate::ypf::create(&[("proof.txt".into(), b"real update\r\n".to_vec(), false)], 474, false, &update_path)?;
        let update = Loc::Path(update_path);
        std::fs::write(pac.join("update3.ypf"), [1])?;
        let settings = EngineSettings::default();
        let task = Task::silent();
        let game = YurisEngine.open(&fixture.0)?;
        let c = game.load(&placeholder, &settings, &task)?;
        assert_eq!(c.bytes.as_slice(), [1]);
        assert!(matches!(c.body, Body::Info(lines) if lines.iter().any(|s| s.starts_with("00000000  01"))));
        assert!(game.children(&placeholder, &settings)?.is_empty());
        assert_eq!(game.load(&update, &settings, &task)?.info, "YPF 474");
        let items = game.children(&update, &settings)?;
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].name, "proof.txt");
        assert_eq!(game.load(&items[0].loc, &settings, &task)?.bytes.as_slice(), b"real update\r\n");
        Ok(())
    }

    #[test]
    fn archive_scope_is_not_inherited_by_subdirectories_or_neighbor_installs() {
        let root = Path::new("game");
        assert!(is_install_archive_path(root, &root.join("cg.ypf")));
        assert!(is_install_archive_path(root, &root.join("PAC/cg.ypf")));
        for path in ["pac/backup/cg.ypf", "补丁/cg.ypf", "pac/../补丁/cg.ypf"] {
            assert!(!is_install_archive_path(root, &root.join(path)));
        }
        assert!(!is_install_archive_path(root, Path::new("game-cn/pac/cg.ypf")));
    }

    #[cfg(unix)]
    #[test]
    fn active_path_alias_is_not_allowed_to_import_a_patch_archive() -> Result<()> {
        let t = crate::samples::TempDir::new("loose-474-alias");
        let pac = t.0.join("pac");
        let other = t.0.join("patch");
        std::fs::create_dir_all(&pac)?;
        std::fs::create_dir_all(&other)?;
        let src = other.join("cg.ypf");
        std::fs::write(&src, fake_ypf(290))?;
        let alias = pac.join("cg.ypf");
        std::os::unix::fs::symlink(src.canonicalize()?, &alias)?;
        assert_eq!(archive_scope(&t.0, &alias), tr!("独立来源（未并入当前安装）", "Separate source (not merged into the current installation)"));
        Ok(())
    }

    #[test]
    #[ignore = "requires the VNAB_EUPHORIA_HD installation; decodes gallery samples"]
    fn euphoria_hd_gallery_availability() -> Result<()> {
        let root = PathBuf::from(std::env::var("VNAB_EUPHORIA_HD")?);
        let settings = EngineSettings::default();
        let task = Task::silent();
        let game = YurisEngine.open(&root)?;
        let pac = root.join("pac");
        let declared = crate::game::archives(&root, None)?;
        assert_eq!(declared.len(), 6);
        assert!(declared.iter().all(|p| p.parent() == Some(pac.as_path())));
        let declared_entries = declared.iter().try_fold(0, |sum, file| {
            let head = crate::game::ypf_prefix(file)?.context("expected a YPF header")?;
            Ok::<_, anyhow::Error>(sum + crate::io::u32_at(&head, 8).context("YPF count")?)
        })?;
        assert_eq!(declared_entries, 14_100);
        for path in &declared {
            let loc = Loc::Path(path.clone());
            assert_eq!(game.load(&loc, &settings, &task)?.info, "YPF 474");
            assert!(!game.children(&loc, &settings)?.is_empty(), "{}", path.display());
        }
        for n in 1..=3 {
            let loc = Loc::Path(pac.join(format!("update{n}.ypf")));
            let preview = game.load(&loc, &settings, &task)?;
            assert_eq!(preview.bytes.as_slice(), [1]);
            assert!(matches!(preview.body, Body::Info(lines) if lines.iter().any(|s| s.starts_with("00000000  01"))));
            assert!(game.children(&loc, &settings)?.is_empty());
        }

        let active = Loc::Path(pac.join("cg.ypf"));
        assert!(!game.children(&active, &settings)?.is_empty());
        assert!(!declared.iter().any(|p| p.starts_with(root.join("补丁"))));
        assert!(!game.children(&Loc::Path(root.join("补丁/步兵补丁/cg.ypf")), &settings)?.is_empty());
        for (loc, version, scope) in [
            (active, 474, tr!("当前安装", "Current installation")),
            (
                Loc::Path(root.join("补丁/原版备份/cg.ypf")),
                474,
                tr!("独立来源（未并入当前安装）", "Separate source (not merged into the current installation)"),
            ),
            (
                Loc::Path(root.join("补丁/步兵补丁/cg.ypf")),
                290,
                tr!("独立来源（未并入当前安装）", "Separate source (not merged into the current installation)"),
            ),
        ] {
            let c = game.load(&loc, &settings, &task)?;
            assert_eq!(c.info, format!("YPF {version}"));
            assert!(c.notes.contains(&prop(tr!("资源范围", "Resource scope"), scope)));
        }

        let dir = Loc::Path(root.join("緊急回避用ダミー画像"));
        let items = game.children(&dir, &settings)?;
        assert_eq!(items.len(), 3);
        for item in items {
            assert_eq!(item.tag.media, Media::Image);
            let content = game.load(&item.loc, &settings, &task)?;
            let Body::Image(frames) = content.body else { bail!("{} did not decode as an image", item.name) };
            assert_eq!(frames.len(), 1);
            let frame = &frames[0];
            frame.check()?;
            println!("{}: {}x{}, loose placeholder only", item.name, frame.width, frame.height);
        }

        use vnab_core::engine::Shelf;
        let gallery = game.gallery(&settings, &task)?.context("expected the Euphoria HD gallery")?;
        let index = gallery.index();
        for (shelf, expected) in [(Shelf::Sprite, 763), (Shelf::Cg, 1610), (Shelf::Other, 1466)] {
            let mut items = index.iter().filter(|g| g.shelf == shelf).flat_map(|g| &g.items);
            let first = items.next().context("expected pictures on every shelf")?;
            let count = first.count.unwrap_or(0) + items.map(|item| item.count.unwrap_or(0)).sum::<usize>();
            assert_eq!(count, expected, "{shelf:?}");
            let (variant, _) = gallery.variants(&first.key).into_iter().next().context("missing variant")?;
            let frames = gallery.render(&first.key, &variant, &task)?;
            assert_eq!(frames.len(), 1);
            frames[0].check()?;
            println!("{shelf:?}: {count} images; sample {}×{}", frames[0].width, frames[0].height);
        }
        Ok(())
    }

    #[test]
    #[ignore = "requires VNAB_EUPHORIA_HD; reads all archive members and decodes every gallery PNG"]
    fn euphoria_hd_gallery_full_audit() -> Result<()> {
        use std::collections::BTreeMap;
        use vnab_core::engine::{Gallery, Shelf};

        let root = PathBuf::from(std::env::var("VNAB_EUPHORIA_HD")?);
        let work = crate::samples::TempDir::new("euphoria-hd-gallery-audit");
        let task = Task::silent();
        let game = crate::game::Game::open(Some(root), Some(work.0.clone()))?;
        let gallery = crate::viewer::Viewer::load(&game, None)?;
        let mut expected = BTreeMap::new();
        let mut entries = 0;
        for archive in &game.assets.archives {
            for (i, entry) in archive.index.entries.iter().enumerate() {
                assert!(archive.verify(i)?, "{}: {} failed its stored-data check", archive.name(), entry.path());
                entries += 1;
                if crate::game::ext_of(entry.path()) != "png" {
                    continue;
                }
                let path = crate::assets::normalize(entry.path()).context("invalid PNG path")?;
                let shelf = if path.starts_with("cg\\stand\\") {
                    Shelf::Sprite
                } else if path.starts_with("cg\\ev\\") {
                    Shelf::Cg
                } else {
                    Shelf::Other
                };
                let source = format!("{}\\{}", archive.name(), entry.path()).to_ascii_lowercase();
                assert!(expected.insert(source, shelf).is_none(), "duplicate PNG archive path");
            }
        }
        assert_eq!((entries, expected.len(), gallery.backgrounds().len()), (14_100, 3_834, 132));
        // Confirmed independently from the nested LHA: exact names and dimensions.
        let mut masks = BTreeMap::new();
        for (i, dimensions) in [(419, 315), (389, 297), (343, 275), (314, 288), (330, 302)].into_iter().enumerate() {
            let source = format!("cgsys.ypf\\cgsys\\csel\\btn_c01_mask.lzh\\btn_c{:02}_mask.png", i + 1);
            expected.insert(source.clone(), Shelf::Other);
            masks.insert(source, dimensions);
        }
        let mut mask_items = Vec::new();
        for group in gallery.index() {
            for item in group.items {
                let variants = gallery.variants(&item.key);
                assert_eq!(item.count, Some(variants.len()), "{}", item.label);
                for (variant, _) in variants {
                    let info = gallery.info(&item.key, &variant).with_context(|| item.label.clone())?;
                    assert_eq!(info.layers.len(), 1, "{}", item.label);
                    let source = &info.layers[0].source;
                    assert_eq!(expected.remove(&source.to_ascii_lowercase()), Some(group.shelf), "unexpected, duplicated or misclassified: {source}");
                    let frames = gallery.render(&item.key, &variant, &task).with_context(|| source.clone())?;
                    assert_eq!(frames.len(), 1, "{source}");
                    frames[0].check()?;
                    assert_eq!(info.canvas, (frames[0].width, frames[0].height), "{source}");
                    if let Some(size) = masks.remove(&source.to_ascii_lowercase()) {
                        assert_eq!(info.canvas, size, "{source}");
                        mask_items.push((item.key.clone(), variant));
                    }
                }
            }
        }
        assert!(expected.is_empty(), "gallery omitted {} PNGs: {:?}", expected.len(), expected.keys().take(8).collect::<Vec<_>>());
        assert!(masks.is_empty(), "nested masks omitted");
        assert_eq!(gallery.export(&mask_items, &work.0.join("mask-export"), &task)?, 5);
        println!("14,100 member checks passed; 3,834 direct PNGs and 5 nested masks rendered once on the expected shelf; 132 backgrounds");
        Ok(())
    }

    #[test]
    #[ignore = "requires VNAB_EUPHORIA_HD; validates the independent replacement CG package"]
    fn euphoria_hd_replacement_gallery() -> Result<()> {
        use std::collections::BTreeSet;
        use vnab_core::engine::Shelf;

        let root = PathBuf::from(std::env::var("VNAB_EUPHORIA_HD")?).join("补丁/步兵补丁");
        let task = Task::silent();
        let settings = EngineSettings::default();
        assert!(YurisEngine.local_layout_evidence(&root)?.is_some());
        let game = YurisEngine.open_task(&root, &task)?;
        let path = root.join("cg.ypf");
        let loc = Loc::Path(path.clone());
        assert!(!game.children(&loc, &settings)?.is_empty());
        let preview = game.load(&loc, &settings, &task)?;
        assert!(preview.notes.contains(&prop(tr!("资源范围", "Resource scope"), tr!("独立封包", "Standalone archive"))));
        let archive = crate::ypf::Archive::open(&path)?;
        assert_eq!(archive.index.entries.len(), 2844);
        let mut expected = BTreeSet::new();
        for (i, entry) in archive.index.entries.iter().enumerate() {
            assert!(archive.verify(i)?, "{}", entry.path());
            assert!(expected.insert(format!("cg.ypf\\{}", entry.path()).to_ascii_lowercase()));
        }
        let gallery = game.gallery(&settings, &task)?.context("expected a gallery for the standalone patch")?;
        let mut counts = [0; 3];
        for g in gallery.index() {
            let count = &mut counts[Shelf::ALL.iter().position(|s| *s == g.shelf).context("unknown shelf")?];
            for item in &g.items {
                for (variant, _) in gallery.variants(&item.key) {
                    let info = gallery.info(&item.key, &variant).context("missing patch preview metadata")?;
                    assert!(expected.remove(&info.layers[0].source.to_ascii_lowercase()), "{}", info.layers[0].source);
                    let frames = gallery.render(&item.key, &variant, &task)?;
                    assert_eq!(frames.len(), 1);
                    frames[0].check()?;
                    *count += 1;
                }
            }
        }
        assert!(expected.is_empty(), "{} patch pictures missing", expected.len());
        assert!(counts.iter().all(|&n| n > 0));
        println!("YPF 290: all 2844 pictures verified and rendered; Sprite/CG/Other = {counts:?}");
        Ok(())
    }

    #[test]
    #[ignore = "requires VNAB_EUPHORIA_HD; compares the character/form index of all three CG archives"]
    fn euphoria_hd_sprite_classification() -> Result<()> {
        use vnab_core::engine::Shelf;
        let root = PathBuf::from(std::env::var("VNAB_EUPHORIA_HD")?);
        let settings = EngineSettings::default();
        let task = Task::silent();
        let expected: [(&str, &[(&str, usize)]); 10] = [
            ("01_nem", &[("nem01", 80), ("nem02", 87), ("nem03", 8), ("nem03x", 8), ("nem04", 16)]),
            ("02_kan", &[("kan01", 83), ("kan02", 113)]),
            ("03_rin", &[("rin01", 94), ("rin02", 6)]),
            ("04_rik", &[("rik01", 53), ("rik02", 62)]),
            ("05_nat", &[("nat01", 97), ("nat02", 3)]),
            ("11_miy", &[("miy01", 11)]),
            ("12_mb1", &[("mb101", 16)]),
            ("13_mb2", &[("mb201", 17)]),
            ("14_mg1", &[("mg101", 5)]),
            ("15_mg2", &[("mg201", 4)]),
        ];
        for path in [root.clone(), root.join("补丁/原版备份"), root.join("补丁/步兵补丁")] {
            let game = YurisEngine.open(&path)?;
            let gallery = game.gallery(&settings, &task)?.context("sprite gallery")?;
            let groups: Vec<_> = gallery.index().into_iter().filter(|g| g.shelf == Shelf::Sprite).collect();
            assert_eq!(groups.len(), 10, "{}", path.display());
            for (group, (person, expected_forms)) in groups.iter().zip(expected) {
                assert_eq!(group.name, person);
                assert_eq!(group.items.len(), expected_forms.len(), "{person}");
                for (item, &(form, number)) in group.items.iter().zip(expected_forms) {
                    assert_eq!((item.label.as_str(), item.count), (form, Some(number)), "{person}");
                    let variants = gallery.variants(&item.key);
                    assert_eq!(variants.len(), number, "{form}");
                    let prefix = format!("cg.ypf\\cg\\stand\\{person}\\st_{form}_");
                    for (variant, _) in variants {
                        let info = gallery.info(&item.key, &variant).context("sprite source")?;
                        assert!(info.layers[0].source.to_ascii_lowercase().starts_with(&prefix), "{}", info.layers[0].source);
                    }
                    let frames = gallery.render(&item.key, "0", &task)?;
                    frames.first().context("sprite preview")?.check()?;
                }
            }
            println!("{}: 10 characters, 18 forms, 763 PNGs", path.display());
        }
        Ok(())
    }

    #[test]
    #[ignore = "requires VNAB_EUPHORIA_HD; traverses and opens every file of the installation"]
    fn euphoria_hd_installation_walk() -> Result<()> {
        vnab_media::link();
        let root = PathBuf::from(std::env::var("VNAB_EUPHORIA_HD")?);
        let task = Task::silent();
        let settings = EngineSettings::default();
        let game = YurisEngine.open(&root)?;
        let mut dirs = vec![root.clone()];
        let mut failures = Vec::new();
        let mut count = 0;
        while let Some(dir) = dirs.pop() {
            for entry in std::fs::read_dir(&dir)? {
                let entry = entry?;
                let p = entry.path();
                let kind = entry.file_type()?;
                if kind.is_dir() {
                    dirs.push(p);
                    continue;
                }
                if !kind.is_file() {
                    continue;
                }
                count += 1;
                let loc = Loc::Path(p.clone());
                let rel = p.strip_prefix(&root)?;
                let result = (|| -> Result<_> {
                    let c = game.load(&loc, &settings, &task)?;
                    if game.is_archive(&p) {
                        assert!(!game.children(&loc, &settings)?.is_empty(), "{}", rel.display());
                    }
                    if let Body::Image(frames) = &c.body {
                        assert!(!frames.is_empty());
                        for f in frames {
                            f.check()?;
                        }
                    }
                    match crate::game::ext_of(&entry.file_name().to_string_lossy()).as_str() {
                        "sd" => {
                            assert!(matches!(c.body, Body::Text { .. }), "{}", rel.display());
                            assert_eq!(crate::save::Save::parse(&c.bytes)?.build()?, *c.bytes, "{}", rel.display());
                        }
                        "rar" => {
                            assert!(matches!(c.body, Body::Text { ref lines, .. } if lines.len() == 3), "{}", rel.display());
                            assert!(c.info.starts_with("RAR4"));
                        }
                        "asm" | "c" | "bat" => {
                            assert!(matches!(c.body, Body::Text { .. }) && !c.info.starts_with(tr!("二进制", "Binary")), "{}", rel.display());
                            if p.extension().is_some_and(|e| e.eq_ignore_ascii_case("bat")) {
                                assert!(matches!(c.body, Body::Text { ref lines, .. } if lines.iter().any(|s| s.contains("补丁"))));
                            }
                        }
                        _ => {}
                    }
                    Ok(c.info)
                })();
                match result {
                    Ok(info) => println!("{}: {info}", rel.display()),
                    Err(e) => failures.push(format!("{}: {e:#}", rel.display())),
                }
            }
        }
        assert!(failures.is_empty(), "{} files failed preview:\n{}", failures.len(), failures.join("\n"));
        assert!(count >= 48);
        let backup = root.join("补丁/原版备份");
        assert!(YurisEngine.local_layout_evidence(&backup)?.is_some());
        let independent = YurisEngine.open(&backup)?;
        let gallery = independent.gallery(&settings, &task)?.context("original backup gallery")?;
        let index = gallery.index();
        let count: usize = index.iter().flat_map(|g| &g.items).filter_map(|i| i.count).sum();
        assert_eq!(count, 2842);
        for shelf in vnab_core::engine::Shelf::ALL {
            let item = index.iter().find(|g| g.shelf == shelf).and_then(|g| g.items.first()).context("backup gallery shelf")?;
            let (variant, _) = gallery.variants(&item.key).into_iter().next().context("backup gallery variant")?;
            gallery.render(&item.key, &variant, &task)?.first().context("backup image")?.check()?;
        }
        Ok(())
    }

    fn decode_packet_pair(decoder: &mut Decoder, around: f64) -> Result<()> {
        let (mut video, mut audio) = (false, false);
        for _ in 0..300 {
            match decoder.next_item()? {
                Some(VideoItem::Video { pts, width, height, rgba }) if (pts - around).abs() <= 2.0 => {
                    assert_eq!((width, height, rgba.len()), (1024, 768, 1024 * 768 * 4));
                    video = true;
                }
                Some(VideoItem::Audio { pts, samples }) if (pts - around).abs() <= 2.0 => {
                    assert!(!samples.is_empty() && samples.iter().all(|s| s.is_finite()));
                    audio = true;
                }
                None => break,
                _ => {}
            }
            if video && audio {
                return Ok(());
            }
        }
        bail!("no video/audio pair near {around:.2}s (video={video}, audio={audio})")
    }

    #[test]
    #[ignore = "requires VNAB_EUPHORIA_HD and the repository media DLL"]
    fn euphoria_hd_streams_play_and_seek() -> Result<()> {
        vnab_media::link();
        let root = PathBuf::from(std::env::var("VNAB_EUPHORIA_HD")?);
        let game = YurisEngine.open(&root)?;
        let settings = EngineSettings::default();
        let task = Task::silent();
        let pac = root.join("pac");
        let items = game.children(&Loc::Path(pac), &settings)?;
        let videos: Vec<_> = items.iter().filter(|i| i.tag.media == Media::Video).collect();
        assert_eq!(videos.len(), 6);
        for item in videos {
            let content = game.load(&item.loc, &settings, &task)?;
            let Body::Video(source @ MovieSource::File(_)) = content.body else { bail!("{}: {:?}", item.name, content.body) };
            assert!(content.bytes.is_empty());
            let mut decoder = Decoder::open_playback(open_source(&source)?, 48_000, 2)?;
            let mid = decoder.info.seconds / 2.0;
            assert!(decoder.info.has_audio && mid > 5.0);
            let expected = if item.name.eq_ignore_ascii_case("OP.ypf") { "mp2" } else { "mp3" };
            assert_eq!(decoder.info.detail.as_ref().context("media metadata")?.audio_codec, expected);
            decode_packet_pair(&mut decoder, 0.0).with_context(|| item.name.clone())?;
            decoder.seek(mid)?;
            decode_packet_pair(&mut decoder, mid).with_context(|| item.name.clone())?;
            decoder.seek(0.0)?;
            decode_packet_pair(&mut decoder, 0.0).with_context(|| item.name.clone())?;
            println!("{}: startup, seek and restart passed ({expected})", item.name);
        }
        Ok(())
    }
}
