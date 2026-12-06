//! 样本：每个游戏的过滤器（静态找到的、靠踩定的）、读取编码，每个封包抽成员读出来（读的时候核对 Adler-32）。

use std::collections::BTreeMap;

use crate::game::Game;
use crate::samples;

#[test]
#[ignore = "需要样本游戏（VNAB_KRKR_SAMPLES）"]
fn archives_decode() {
    let mut bad_archives = Vec::new();
    for g in samples::games() {
        let t = samples::TempDir::new("xp3s");
        let game = Game::open_with(Some(g.clone()), Some(t.0.clone()), false).unwrap();
        println!("{}  读取编码 {:?}", g.display(), game.encoding.map(|c| c.name()));
        for f in &game.found {
            println!("   {} ← {}", f.scheme.detail(), f.from);
        }
        for n in &game.notes {
            println!("   ! {n}");
        }
        for a in &game.archives {
            let Some(scheme) = &a.scheme else {
                bad_archives.push(format!("{}：{:?}", a.path.display(), a.problems));
                continue;
            };
            let (mut ok, mut bad) = (0, Vec::new());
            let step = a.entries.len() / 60 + 1;
            for (i, e) in a.entries.iter().enumerate().step_by(step) {
                if e.notice || e.size > 8 << 20 {
                    continue;
                }
                match a.read(i) {
                    Ok(_) => ok += 1,
                    Err(e) => bad.push(format!("{e:#}")),
                }
            }
            let mut kinds: BTreeMap<String, usize> = BTreeMap::new();
            for e in &a.entries {
                *kinds.entry(crate::game::ext_of(&e.name)).or_default() += 1;
            }
            let mut kinds: Vec<_> = kinds.into_iter().collect();
            kinds.sort_by_key(|k| std::cmp::Reverse(k.1));
            kinds.truncate(6);
            println!("   {} {} ← {} 成员 {} ok {ok} bad {} {:?} {kinds:?}", a.name(), scheme.detail(), a.scheme_from, a.entries.len(), bad.len(), bad.first());
            assert!(bad.is_empty(), "{}: {bad:?}", a.path.display());
        }
    }
    println!("定不了过滤器的封包：{bad_archives:#?}");
}

/// 样本：虚拟路径的根下只有基础存储（`data`）的成员、目录和各独立存储的文件夹（`bgimage.xp3>`）；挂成自动搜索路径的封包的成员
/// 在自己的文件夹里，替换了别处同名文件的列在被替换的位置、标 update，被替换的那一份标 update。只读样本，工作目录在临时目录。
#[test]
#[ignore = "需要样本游戏（VNAB_KRKR_SAMPLES）"]
fn auto_paths_keep_storages_apart() {
    use crate::browse::tree::{KrkrLoc, vfs_items};
    use vnab_core::browse::ItemKind;
    for g in samples::games() {
        let t = samples::TempDir::new("autopaths");
        let game = std::sync::Arc::new(Game::open(Some(g.clone()), Some(t.0.clone())).unwrap());
        println!("{}  自动搜索路径 {:?}", g.display(), game.mounts);
        for n in &game.notes {
            println!("   ! {n}");
        }
        let top = vfs_items(&game, "", &[]);
        let members = game.members();
        let placed = members.values().filter(|&&(a, i)| game.placed(a, i).is_some()).count();
        let replaced = game.archives.iter().enumerate().map(|(a, x)| (0..x.entries.len()).filter(|&i| game.replaced_by(a, i).is_some()).count()).sum::<usize>();
        println!("   根下 {} 项；按自动搜索路径替换的成员 {placed}，被替换的 {replaced}", top.len());
        for it in &top {
            match it.loc.engine::<KrkrLoc>() {
                // 根下的文件只能是基础存储的成员，或替换了基础存储里同名文件的成员。
                Some(KrkrLoc::Entry { arc, index, .. }) => {
                    let a = game.index_of(&arc.path).unwrap();
                    assert!(
                        Some(a) == game.base || game.placed(a, *index).is_some_and(|p| !p.contains('>')),
                        "{}：根下有 {} 的 {}",
                        g.display(),
                        arc.name(),
                        it.name
                    );
                }
                Some(KrkrLoc::Vfs { dir, .. }) if dir.ends_with('>') => assert_eq!(it.kind, ItemKind::Group),
                _ => {}
            }
        }
        for (a, arc) in game.archives.iter().enumerate().filter(|(a, _)| Some(*a) != game.base) {
            let folder = game.shown(&arc.path);
            let top_name = folder.split('/').next().unwrap();
            let kept = (0..arc.entries.len()).any(|i| members.values().any(|&m| m == (a, i)) && game.placed(a, i).is_none());
            if kept {
                assert!(top.iter().any(|it| it.name == top_name), "{}：根下没有 {top_name}", g.display());
            }
            if let Some(n) = game.mounted_at(a) {
                println!("   {folder}（自动搜索路径第 {n} 项）");
            }
        }
        // 每个挂上的存储根上的成员：在自己的文件夹里，或列在被替换的位置（标 update），或被后挂上的替换。
        for m in &game.mounts {
            let crate::autopath::Mount::Archive(a) = *m else { continue };
            let arc = &game.archives[a];
            for (i, _) in arc.entries.iter().enumerate().filter(|(_, e)| !e.notice && !e.name.contains('/')) {
                let at = game.vfs_display_path(a, i).unwrap();
                if game.replaced_by(a, i).is_some() {
                    continue;
                }
                let (dir, leaf) = at.rsplit_once('/').map_or(("", at.as_str()), |(d, l)| (d, l));
                let list = vfs_items(&game, dir, &[]);
                let it = list.iter().find(|it| it.name == leaf).unwrap_or_else(|| panic!("{}：{at} 不在虚拟路径里", g.display()));
                if game.placed(a, i).is_some() {
                    assert_eq!(it.tag.origin.as_ref().map(|o| o.label.as_str()), Some("update"), "{}：{at}", g.display());
                }
                break;
            }
        }
        if let Some((a, i)) = game.find("bg12d.png") {
            println!("   bg12d.png → {}", game.vfs_display_path(a, i).unwrap());
        }
        let scn_updates = vfs_items(&game, "scn", &[]).iter().filter(|it| it.tag.origin.as_ref().is_some_and(|o| o.label == "update")).count();
        println!("   scn/ 下标 update 的 {scn_updates}");
    }
}
