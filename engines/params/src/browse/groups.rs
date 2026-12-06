//! 封包里的虚拟文件夹（见 [`vnab_kit::groups`]），**只供浏览**：图片按图库（params.dat 的合成方案）分：立绘 → 人物 → 服装，CG → 分组；
//! 归不到的按名字分，每个成员都列出。

#[cfg(test)]
use std::path::Path;

pub use vnab_kit::groups::*;

use crate::compose;

/// 一个封包的虚拟文件夹树（见 [`vnab_kit::groups::tree`]）。`arc` 是封包名（`sp01`，资源名 `封包:\名字` 的前半）。
pub fn tree(names: &[String], arc: &str, plan: Option<&Plan>, max: usize) -> Option<Node> {
    let arc = arc.to_lowercase();
    vnab_kit::groups::tree(names, plan, max, |name| format!("{arc}:\\{}", stem(name)))
}

/// 图库的分类。
pub fn plan(plans: &[compose::Plan]) -> Plan {
    let mut plan = Plan::default();
    let mut pages = [Skel { page: Some(Page::Sprites), ..Default::default() }, Skel { page: Some(Page::Cg), ..Default::default() }];
    for p in plans {
        let (pi, titles) = if p.kind != compose::PlanKind::Cg {
            (0, [p.character.clone().unwrap_or_else(crate::gallery::other_section), p.outfit.clone()])
        } else {
            (1, [String::new(), p.group.clone()])
        };
        let mut here = vec![pi];
        let mut node = &mut pages[pi];
        for title in titles.iter().filter(|t| !t.is_empty()) {
            let i = node.child(title);
            here.push(i);
            node = &mut node.children[i];
        }
        for (res, _) in &p.layers {
            // 出现在好几处：留共同的那一段路（放在它们共同的上一层）。
            if let Some(r) = crate::res::parse(res) {
                plan.place(format!("{}:\\{}", r.arc(), compose::stem(res)).to_lowercase(), &here);
            }
        }
    }
    plan.skel.children = pages.into();
    plan
}

// ---------------------------------------------------------------- 游戏的图库

/// 算游戏 `root` 的图库分类（和立绘查看器同一份：params.dat 的合成方案 + message.dat 的说话人名，仅用于浏览）。
#[cfg(test)]
pub fn plan_for(root: &Path, work: &Path, params: &crate::params::Params) -> anyhow::Result<Plan> {
    Ok(plan(&compose::plans_with_speakers(params, &compose::speakers_with(root, work, params)?)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| (*s).to_owned()).collect()
    }

    /// 树画成文字：`标题(成员数){子文件夹…}[直接成员…]`。
    fn show(n: &Node, names: &[String]) -> String {
        let folders: Vec<String> = n.folders.iter().map(|f| show(f, names)).collect();
        let members: Vec<&str> = n.members.iter().map(|&i| names[i].as_str()).collect();
        format!("{}({}){{{}}}[{}]", n.label(), n.count(), folders.join(" "), members.join(" "))
    }

    /// 每个样本游戏的每个封包分出来的树：每个成员只出现一次。
    #[test]
    #[ignore = "需要样本游戏目录（VNAB_PARAMS_SAMPLES）"]
    fn sample_trees() {
        for root in crate::samples::games().into_iter().filter(|g| g.join("scr.arc").is_file()) {
            let params = crate::params::Params::load(&root).unwrap();
            let plan = plan_for(&root, &root.join("workplace"), &params).unwrap();
            for arc in crate::cmd::archives(&root).unwrap() {
                let f = std::fs::File::open(&arc).unwrap();
                // SAFETY: read-only mapping of a sample archive; only entry headers are traversed.
                let data = unsafe { memmap2::Mmap::map(&f) }.unwrap();
                let a = crate::link::Archive::parse_partial(&data).unwrap();
                let names: Vec<String> = a.entries.iter().map(|e| e.name.clone()).collect();
                let stem = arc.file_stem().unwrap().to_string_lossy().into_owned();
                if let Some(t) = tree(&names, &stem, Some(&plan), LEVEL_MAX) {
                    assert_eq!(t.all(), (0..names.len()).collect::<Vec<_>>(), "{} {stem}", root.display());
                }
            }
            eprintln!("{} 分组完整", crate::samples::short(&root));
        }
    }

    #[test]
    fn small_archives_stay_flat() {
        let n = names(&["a1.x", "a2.x", "b1.x", "b2.x"]);
        assert!(tree(&n, "x", None, 4).is_none());
        let n = names(&["q.x", "w.x", "e.x", "r.x", "t.x"]);
        assert!(tree(&n, "x", None, 4).is_none());
    }

    #[test]
    fn groups_by_next_word_then_digits() {
        let n = names(&["tree_01.ogg", "tree_02.ogg", "tree_03.ogg", "rock1.ogg", "rock2.ogg", "rock3.ogg", "Rock4.ogg", "sky.ogg", "menu.scr"]);
        let t = tree(&n, "x", None, 5).unwrap();
        assert_eq!(show(&t, &n), "(9){rock(4){}[rock1.ogg rock2.ogg rock3.ogg Rock4.ogg] tree(3){}[tree_01.ogg tree_02.ogg tree_03.ogg]}[sky.ogg menu.scr]");
        assert_eq!(t.all(), (0..9).collect::<Vec<_>>());
        assert_eq!((t.path_to(6), t.path_to(7), t.path_to(1), t.path_to(99)), (Some(vec![0]), Some(vec![]), Some(vec![1]), None));
    }

    #[test]
    fn long_numbers_split_digit_by_digit() {
        let n: Vec<String> = (0..400).map(|i| format!("v{:06}.ogg", i * 7)).collect();
        let t = tree(&n, "x", None, 60).unwrap();
        assert_eq!(t.all(), (0..400).collect::<Vec<_>>());
        fn check(n: &Node, max: usize, depth: usize) {
            assert!(n.members.len() <= max && depth < 6, "{} {}", n.title, n.members.len());
            n.folders.iter().for_each(|f| check(f, max, depth + 1));
        }
        check(&t, 60, 0);
        assert_eq!(t.folders.iter().map(|f| f.label()).collect::<Vec<_>>(), ["v000…", "v001…", "v002…"]);
    }

    fn plan(layers: &[&str], sp: Option<(&str, &str)>, group: &str) -> compose::Plan {
        compose::Plan {
            name: String::new(),
            group: group.into(),
            index: 0,
            label: String::new(),
            layers: layers.iter().map(|s| ((*s).to_owned(), None)).collect(),
            canvas: sp.map(|_| (800, 600)),
            kind: if sp.is_some() { compose::PlanKind::Sprite } else { compose::PlanKind::Cg },
            character: sp.map(|(c, _)| c.to_owned()),
            outfit: sp.map_or(String::new(), |(_, o)| o.to_owned()),
        }
    }

    /// 图片按图库：立绘 → 人物 → 服装；表情 f1 两套服装都用（放在人物那一层）；cover 立绘和 CG 都出现（放在根上）；
    /// 别的封包的同名图不算；不在图库里的按名字分。
    #[test]
    fn images_follow_the_gallery() {
        let _ui = crate::test_lock();
        crate::i18n::set_zh(true);
        let plans = [
            plan(&["sp:\\mio_a", "sp:\\f1"], Some(("Mio", "制服")), "sp"),
            plan(&["sp:\\mio_b", "sp:\\f1"], Some(("Mio", "私服")), "sp"),
            plan(&["sp:\\mio_b", "sp:\\f2"], Some(("Mio", "私服")), "sp"),
            plan(&["sp:\\cover"], Some(("Mio", "制服")), "sp"),
            plan(&["cg:\\ev1"], None, "cg01"),
            plan(&["cg:\\ev2", "sp:\\cover"], None, "cg01"),
        ];
        let p = super::plan(&plans);
        let n = names(&["MIO_A.bmp", "mio_b.bmp", "f1.bmp", "f2.bmp", "ev1.bmp", "cover.bmp", "readme.txt"]);
        let t = tree(&n, "sp", Some(&p), 2).unwrap();
        assert_eq!(show(&t, &n), "(7){立绘 · Mio(4){制服(1){}[MIO_A.bmp] 私服(2){}[mio_b.bmp f2.bmp]}[f1.bmp]}[ev1.bmp cover.bmp readme.txt]");
        assert_eq!(t.all(), (0..7).collect::<Vec<_>>());
        assert!(tree(&n, "sp", Some(&p), 7).is_none());
    }
}
