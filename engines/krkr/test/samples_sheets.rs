//! 样本：数据包解析→文本→再解析、重新写出→再解析；有立绘定义的 PIMG、图层表，各种服装、表情都能拼（图都在）。
//! 环境变量 `SHEET_OUT` 有值时每套服装写一张图到那里。

use std::collections::HashSet;

use rayon::prelude::*;

use crate::compose::{self, Cache};
use crate::datapack::{Pack, is_datapack};
use crate::game::{Game, ext_of};
use crate::{images, samples, sheet, viewer};

#[test]
#[ignore = "需要样本游戏"]
fn data_packs_and_layer_tables() {
    let (mut packs, mut stands) = (0, 0);
    for root in samples::games() {
        let g = Game::open(Some(root.clone()), Some(samples::TempDir::new("sheets").0.clone())).unwrap();
        let list: Vec<(String, (usize, usize))> =
            g.members().into_iter().filter(|x| ["pbd", "txt", "pimg"].contains(&ext_of(x.0).as_str())).map(|(n, at)| (n.to_owned(), at)).collect();
        let cache = Cache::default();
        let index = viewer::Stands::load(&g).unwrap_or_else(|e| panic!("{}: {e:#}", root.display()));
        for (name, (a, i)) in list {
            let b = g.archives[a].read(i).unwrap();
            if is_datapack(&b) {
                let p = Pack::parse(&b, b"").unwrap_or_else(|e| panic!("{name}: {e:#}"));
                assert_eq!(Pack::from_text(&p.to_text()).unwrap(), p, "{name}");
                let again = p.build(b"").unwrap();
                assert_eq!(Pack::parse(&again, b"").unwrap(), p, "{name}");
                let text = crate::ops::to_text(&b, None).unwrap();
                assert!(crate::ops::from_text(&b, &text, None, None).unwrap().is_none(), "{name}");
                packs += 1;
            }
            let layered = ext_of(&name) == "pimg" || sheet::is_table(&g, a, i).unwrap_or_else(|e| panic!("{name}: {e:#}"));
            if !layered {
                continue;
            }
            let Some((sinfo, _)) = index.info(&g, &name).unwrap_or_else(|e| panic!("{name}: {e:#}")) else { continue };
            let s = sheet::open(&g, &cache, a, i).unwrap_or_else(|e| panic!("{name}: {e:#}")).unwrap();
            let mut seen = HashSet::new();
            for (dress, diff) in sinfo.dresses() {
                let faces = sinfo.faces(&dress, &diff);
                for face in &faces {
                    let shown = sinfo.shown(&s.pimg, &dress, &diff, face).unwrap_or_else(|e| panic!("{name} {dress} {diff} {face}: {e:#}"));
                    let plan = s.plan(&g, &shown).unwrap_or_else(|e| panic!("{name}: {e:#}"));
                    assert!(!plan.parts.is_empty(), "{name} {dress} {diff} {face}");
                    seen.insert(plan.parts.iter().map(|p| p.name.clone()).collect::<Vec<_>>());
                }
                if let (Some(out), Some(face)) = (std::env::var_os("SHEET_OUT"), faces.first()) {
                    let plan = s.plan(&g, &sinfo.shown(&s.pimg, &dress, &diff, face).unwrap()).unwrap();
                    let png = images::to_png(&compose::render(&g, &cache, &plan).unwrap()).unwrap();
                    let file = format!("{}_{dress}_{diff}_{face}.png", name.replace('/', "_"));
                    crate::fsx::write(&std::path::Path::new(&out).join(file), &png).unwrap();
                }
            }
            println!("{name}: {} 种画面", seen.len());
            assert!(!seen.is_empty(), "{name}");
            stands += 1;
        }
        // 认得出来的图层表，各层的图都在、都解得开。
        let mut images: Vec<(usize, usize)> = Vec::new();
        for (a, i) in g.members().into_values() {
            if sheet::is_table(&g, a, i).unwrap() {
                for n in sheet::table_images(&g, a, i).unwrap() {
                    images.push(compose::find_image(&g, &n).unwrap().unwrap_or_else(|| panic!("{n}")));
                }
            }
        }
        images.par_iter().for_each(|&(a, i)| drop(images::decode(&g.archives[a].read(i).unwrap()).unwrap_or_else(|e| panic!("{a} {i}: {e:#}"))));
        println!("{}: 图层 {} 张", root.display(), images.len());
    }
    println!("数据包 {packs} 个，立绘 {stands} 个");
    assert!(packs > 0 && stands > 0);
}

/// 样本：存档都能解成文本，没改的写回是原样，换了内容再解开也对。
#[test]
#[ignore = "需要样本游戏"]
fn saves_round_trip() {
    let mut n = 0;
    for root in samples::games() {
        let g = Game::open(Some(root), Some(samples::TempDir::new("saves").0.clone())).unwrap();
        for p in crate::save::list(&g, &[]).unwrap() {
            let b = std::fs::read(&p).unwrap();
            let s = crate::save::Save::parse(&b).unwrap();
            let t = s.to_text().unwrap_or_else(|e| panic!("{}: {e:#}", p.display()));
            assert!(s.with_text(&t).unwrap().is_none(), "{}", p.display());
            assert_eq!(s.build().unwrap(), b, "{}", p.display());
            n += 1;
        }
    }
    println!("存档 {n} 个");
    assert!(n > 0);
}

/// 样本：分层图（PIMG、图层表）给预览、`pic compose` 用的来源。按文件里的显示状态合成的和 `pic export` 拼的一样；
/// 每个有图的层“只显示这一层”合成出来，就是它自己的像素放在它的位置上（单层取像素、显隐规则、位置都对）；
/// 层组隐藏时里面的层不画；隔着插件接口的结果在 `fixture_is_the_same_through_the_interface` 和全量样本里比。
/// 环境变量 `VNAB_KRKR_LAYERED_ONLY` 仅看路径含该子串的游戏，`VNAB_KRKR_LAYERED_MAX` 每个游戏最多检查数量（默认 30）。
#[test]
#[ignore = "需要样本游戏（VNAB_KRKR_SAMPLES）"]
fn layered_pictures() {
    use std::sync::Arc;
    use vnab_core::browse::LayerTree;

    let only = std::env::var("VNAB_KRKR_LAYERED_ONLY").unwrap_or_default();
    let most: usize = std::env::var("VNAB_KRKR_LAYERED_MAX").ok().and_then(|x| x.parse().ok()).unwrap_or(30);
    let mut seen = 0;
    for root in samples::games().into_iter().filter(|r| r.display().to_string().contains(&only)) {
        let g = Arc::new(Game::open(Some(root.clone()), Some(samples::TempDir::new("layered").0.clone())).unwrap());
        let mut list: Vec<(String, (usize, usize))> =
            g.members().into_iter().filter(|x| ["pbd", "txt", "pimg"].contains(&ext_of(x.0).as_str())).map(|(n, at)| (n.to_owned(), at)).collect();
        list.sort_by_key(|x| !x.0.ends_with(".pimg"));
        let cache = Cache::default();
        let mut here = 0;
        for (name, (a, i)) in list {
            if here >= most {
                break;
            }
            let Some(l) = crate::layered::Layers::of_member(&g, a, i).unwrap_or_else(|e| panic!("{name}: {e:#}")) else { continue };
            here += 1;
            let own: Vec<bool> = l.layers.iter().map(|x| x.visible).collect();
            let whole = l.source.compose(&own).unwrap_or_else(|e| panic!("{name}: {e:#}"));
            assert_eq!((whole.width, whole.height), (l.width, l.height), "{name}");
            let plan = compose::plan(&g, &cache, a, i).unwrap().unwrap();
            assert_eq!(whole.pixels, compose::render(&g, &cache, &plan).unwrap().rgba, "{name}：和 pic export 拼的不一样");
            let tree = LayerTree(&l.layers);
            let (w, h) = (i64::from(l.width), i64::from(l.height));
            for k in (0..l.layers.len()).filter(|&k| l.layers[k].pixels) {
                let x = &l.layers[k];
                let one = l.source.layer(k).unwrap_or_else(|e| panic!("{name} {}: {e:#}", x.name));
                assert_eq!((i64::from(one.width), i64::from(one.height)), (x.width, x.height), "{name} {}", x.name);
                let solo = l.source.compose(&tree.solo(&own, k)).unwrap();
                // 画布上它的范围里是它自己的像素，范围外全透明。
                for y in 0..h {
                    for cx in 0..w {
                        let at = ((y * w + cx) * 4) as usize;
                        let (sx, sy) = (cx - x.left, y - x.top);
                        let want = if (0..x.width).contains(&sx) && (0..x.height).contains(&sy) {
                            let from = ((sy * x.width + sx) * 4) as usize;
                            &one.pixels[from..from + 4]
                        } else {
                            &[0u8; 4][..]
                        };
                        assert_eq!(&solo.pixels[at..at + 4], want, "{name} 只显示 {}：({cx},{y})", x.name);
                    }
                }
            }
            // 层组隐藏：里面的层都不画。
            for gi in (0..l.layers.len()).filter(|&k| l.layers[k].group) {
                let mut off = own.clone();
                off[gi] = false;
                let inside: Vec<usize> = (0..l.layers.len()).filter(|&k| tree.inside(k, gi)).collect();
                let mut without = own.clone();
                for k in &inside {
                    without[*k] = false;
                }
                without[gi] = false;
                assert_eq!(l.source.compose(&off).unwrap().pixels, l.source.compose(&without).unwrap().pixels, "{name} 层组 {}", l.layers[gi].name);
            }
            if name.ends_with("title_bg.pimg") {
                println!("{name}: {}×{} {:?}", l.width, l.height, l.layers.iter().map(|x| (&x.name, x.visible, &x.blend)).collect::<Vec<_>>());
                assert_eq!(l.layers.len(), 3, "{name}");
            }
        }
        println!("{}: 分层图 {here} 个", root.display());
        seen += here;
    }
    assert!(seen > 0);
}
