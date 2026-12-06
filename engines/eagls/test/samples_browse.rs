//! 样本游戏（环境变量 `VNAB_EAGLS_SAMPLES`，只读）：像浏览器那样逐层列出，每个封包的每个成员按内容认种类，
//! 脚本全部预览（文本再读回要和原成员逐字节相同），影片全部探一遍，图片、声音各抽一些预览；游戏目录里的散文件也认一遍。

use std::collections::BTreeMap;

use super::content::{Kind, file_kind, member_kind};
use super::*;
use crate::script::Script;
use vnab_core::browse::Body;

#[test]
#[ignore = "需要样本游戏（VNAB_EAGLS_SAMPLES）"]
fn samples_preview_like_the_browser() {
    let mut games = 0;
    for root in crate::samples::games() {
        games += 1;
        let g = EaglsGame::open(&root).unwrap_or_else(|e| panic!("{}: {e:#}", root.display()));
        let s = EngineSettings::new();
        let task = Task::silent();
        let mut counts: BTreeMap<String, usize> = BTreeMap::new();
        let mut previewed = 0;
        let top = g.children(&Loc::Path(root.clone()), &s).unwrap();
        let subs: Vec<Item> =
            top.iter().filter(|i| i.kind == ItemKind::Dir && !i.name.eq_ignore_ascii_case("workplace")).flat_map(|d| g.children(&d.loc, &s).unwrap()).collect();
        let mut seen: BTreeMap<Kind, usize> = BTreeMap::new();
        let mut check = |it: &Item, label: &str| {
            let bytes = it.loc.read().unwrap_or_else(|e| panic!("{label}/{}: {e:#}", it.name));
            let head = &bytes[..bytes.len().min(64)];
            let kind = match (&it.loc, it.loc.engine::<EaglsLoc>()) {
                (Loc::Path(p), _) => file_kind(&g.game, p, head),
                (_, Some(EaglsLoc::Entry { arc, .. })) => member_kind(&g.game, &arc.path, &it.name, head),
                _ => Kind::Other,
            };
            *counts.entry(format!("{label} {kind:?}")).or_default() += 1;
            let n = seen.entry(kind).or_default();
            *n += 1;
            // 脚本、影片全看；其他种类每 40 个看一个。
            if !matches!(kind, Kind::Script | Kind::Video) && *n % 40 != 1 {
                return;
            }
            let c = g.load(&it.loc, &s, &task).unwrap_or_else(|e| panic!("{label}/{}: {e:#}", it.name));
            previewed += 1;
            match (&c.body, kind) {
                (Body::Text { lines, table, tree, .. }, Kind::Script) => {
                    assert!(table.is_some() && tree.is_some());
                    let (back, _) = Script::from_text(&lines.join("\r\n")).unwrap();
                    assert_eq!(back.build(&g.game.keys.data).unwrap(), bytes, "{label}/{} 文本读回", it.name);
                }
                (Body::Image(f), Kind::Gr | Kind::Bmp | Kind::Png) => {
                    assert!(f.iter().all(|f| f.pixels.len() == f.width as usize * f.height as usize * 4));
                }
                (Body::Audio(a), Kind::Ogg | Kind::Wav) => assert!(a.rate > 0 && !a.channels.is_empty(), "{label}/{}", it.name),
                (Body::Text { .. }, Kind::Other | Kind::Bmp) | (Body::Video(_) | Body::Info(_), Kind::Video) => {}
                _ => panic!("{label}/{}：种类 {kind:?} 和预览内容不匹配", it.name),
            }
        };
        for it in top.iter().chain(&subs) {
            match it.kind {
                ItemKind::Dir | ItemKind::Group => {}
                ItemKind::File => check(it, "loose"),
                ItemKind::Archive => {
                    let Loc::Path(idx) = &it.loc else { unreachable!() };
                    let arc = g.open_archive(idx).unwrap_or_else(|e| panic!("{}: {e:#}", idx.display()));
                    let members = g.children(&it.loc, &s).unwrap_or_else(|e| panic!("{}: {e:#}", it.name));
                    // 虚拟文件夹：一路展开，每个成员只出现一次。
                    let mut stack = members;
                    let mut flat = Vec::new();
                    while let Some(m) = stack.pop() {
                        if m.kind == ItemKind::Group {
                            stack.extend(g.children(&m.loc, &s).unwrap());
                        } else {
                            flat.push(m);
                        }
                    }
                    assert_eq!(flat.len(), arc.index.entries.len(), "{}", it.name);
                    let pak_len = std::fs::metadata(&arc.pak).map_or(0, |m| m.len());
                    for m in &flat {
                        // 超出 .pak 末尾的成员（被截断的封包）读不出来：读的时候报错，这里核对一下就跳过。
                        let Some(EaglsLoc::Entry { index, .. }) = m.loc.engine::<EaglsLoc>() else { continue };
                        if arc.index.entries.get(*index).is_some_and(|e| e.offset + e.size > pak_len) {
                            assert!(m.loc.read().is_err());
                            continue;
                        }
                        check(m, &it.name);
                    }
                }
            }
        }
        // 工具菜单里的都是真命令。
        for t in g.tools(&s) {
            let mut args = t.args.clone();
            args.push("-h".to_owned());
            crate::cmd::run(&args, &Task::silent()).unwrap_or_else(|e| panic!("{:?}: {e:#}", t.args));
        }
        eprintln!("{}：预览了 {previewed} 个；{counts:?}", root.display());
    }
    assert!(games >= 3, "样本里的游戏目录太少：{games}");
}

/// 样本游戏的图库：都建得出来；查看器的索引、变体、合成、导出都走得通（导出到临时目录）。
#[test]
#[ignore = "需要样本游戏（VNAB_EAGLS_SAMPLES）"]
fn samples_gallery_view() {
    for root in crate::samples::games() {
        let g = EaglsGame::open(&root).unwrap();
        let task = Task::silent();
        let Some(view) = g.gallery(&EngineSettings::new(), &task).unwrap() else { panic!("{}: 没有图库", root.display()) };
        let index = view.index();
        assert!(!index.is_empty(), "{}: 图库是空的", root.display());
        let item = &index[0].items[0].key;
        let variants = view.variants(item);
        assert!(!variants.is_empty());
        let frames = view.render(item, &variants[0].0, &task).unwrap();
        assert!(frames[0].width > 0 && frames[0].pixels.len() == frames[0].width as usize * frames[0].height as usize * 4);
        let out = crate::samples::TempDir::new("gallery");
        let n = view.export(&[(item.clone(), variants[0].0.clone())], &out.0, &task).unwrap();
        assert_eq!(n, 1, "{}: {:?}", root.display(), task.errors());
        eprintln!("{}：{} 类", root.display(), index.len());
    }
}
