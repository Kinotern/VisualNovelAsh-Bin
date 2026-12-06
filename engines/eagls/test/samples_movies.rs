//! 样本游戏（每个发行商挑第一个游戏）：没有声音的影片预览时列出脚本里的全部配乐方案（`MovieSource::Scored`），
//! 出现多的在前，选中时声音解得出来。立绘查看器：信息、默认导出目录、两种导出选项。

use super::*;
use std::collections::BTreeMap;
use vnab_core::browse::{Body, MovieSource};
use vnab_core::engine::GalleryExport;

fn representative() -> Vec<std::path::PathBuf> {
    let mut picked: BTreeMap<std::path::PathBuf, std::path::PathBuf> = BTreeMap::new();
    for g in crate::samples::games() {
        picked.entry(g.parent().map(Path::to_path_buf).unwrap_or_default()).or_insert(g);
    }
    picked.into_values().collect()
}

#[test]
#[ignore = "需要样本游戏（VNAB_EAGLS_SAMPLES）"]
fn samples_silent_movies_list_scores() {
    let (mut scored, mut decoded) = (0usize, 0usize);
    for root in representative() {
        let g = EaglsGame::open(&root).unwrap();
        let s = EngineSettings::new();
        let task = Task::silent();
        for p in crate::port::loose_files(&g.game.root, &g.game.work).unwrap() {
            if content::detect_head(&crate::port::head_of(&p).unwrap()) != content::Kind::Video {
                continue;
            }
            let c = g.load(&Loc::Path(p.clone()), &s, &task).unwrap_or_else(|e| panic!("{}: {e:#}", p.display()));
            let Body::Video(MovieSource::Scored { scores, .. }) = &c.body else { continue };
            assert!(!scores.is_empty() && scores.iter().all(|x| !x.label.is_empty() && !x.places.is_empty() && x.looping), "{}", p.display());
            scored += 1;
            if decoded < 3 {
                let a = (scores[0].audio)().unwrap_or_else(|e| panic!("{}: {e:#}", p.display()));
                assert!(a.frames() > 0 && a.rate > 0);
                decoded += 1;
            }
        }
    }
    eprintln!("列出配乐方案的无声影片 {scored} 个");
    assert!(scored > 0 && decoded > 0);
}

#[test]
#[ignore = "需要样本游戏（VNAB_EAGLS_SAMPLES）"]
fn samples_gallery_info_and_export() {
    for root in representative() {
        let g = EaglsGame::open(&root).unwrap();
        let task = Task::silent();
        let view = g.gallery(&EngineSettings::new(), &task).unwrap().unwrap();
        // 找一张几层叠的立绘（没有就用第一张）。
        let mut pick = None;
        'outer: for grp in view.index() {
            for item in grp.items.into_iter().map(|i| i.key) {
                for (v, _) in view.variants(&item) {
                    let info = view.info(&item, &v).unwrap();
                    if pick.is_none() || info.layers.len() > 1 {
                        pick = Some((item.clone(), v, info));
                    }
                    if pick.as_ref().is_some_and(|p| p.2.layers.len() > 1) {
                        break 'outer;
                    }
                }
            }
        }
        let (item, v, info) = pick.unwrap();
        assert!(info.canvas.0 > 0 && info.frames == 1 && !info.layers.is_empty() && info.layers.iter().all(|l| l.size.0 > 0 && !l.source.is_empty()));
        let frame = view.render(&item, &v, &task).unwrap().remove(0);
        let out = crate::samples::TempDir::new("gallery-export");
        let bg = vnab_core::browse::Frame { width: 1, height: 1, channels: 3, pixels: vec![1, 2, 3], delay_ms: 0 };
        let pngs = |dir: &Path| -> Vec<(u32, u32)> {
            let mut found = Vec::new();
            let mut stack = vec![dir.to_path_buf()];
            while let Some(d) = stack.pop() {
                for e in std::fs::read_dir(&d).into_iter().flatten().flatten() {
                    if e.path().is_dir() {
                        stack.push(e.path());
                    } else {
                        let (_, w, h) = crate::png::decode(&std::fs::read(e.path()).unwrap()).unwrap();
                        found.push((w, h));
                    }
                }
            }
            found
        };
        let one = [(item.clone(), v.clone())];
        assert_eq!(view.export_with(&one, &out.0.join("bg"), &GalleryExport { trim: true, background: Some(bg) }, &task).unwrap(), 1);
        assert_eq!(pngs(&out.0.join("bg")), [(frame.width, frame.height)], "带背景不裁");
        assert_eq!(view.export_with(&one, &out.0.join("trim"), &GalleryExport { trim: true, background: None }, &task).unwrap(), 1);
        let t = pngs(&out.0.join("trim"));
        assert!(t[0].0 <= frame.width && t[0].1 <= frame.height);
        assert_eq!(view.export_with(&one, &out.0.join("full"), &GalleryExport { trim: false, background: None }, &task).unwrap(), 1);
        assert_eq!(pngs(&out.0.join("full")), [(frame.width, frame.height)]);
        eprintln!("{}：{} {} 层 {:?}，裁边后 {:?}", root.display(), info.group, info.layers.len(), info.canvas, t[0]);
    }
}
