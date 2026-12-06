//! 封包里的虚拟文件夹（见 [`vnab_kit::groups`]）：图片按游戏的图库（[`crate::gallery`]，从游戏脚本里算出来的）分：
//! 立绘 / CG → 类别（游戏的绘制例程）→ 一级 → 二级。

pub use vnab_kit::groups::*;

use crate::gallery::Gallery;

/// 一个封包的虚拟文件夹树（见 [`vnab_kit::groups::tree`]）。
pub fn tree(names: &[String], plan: Option<&Plan>, max: usize) -> Option<Node> {
    vnab_kit::groups::tree(names, plan, max, stem)
}

/// 图库的分类。
pub fn plan(g: &Gallery) -> Plan {
    let mut plan = Plan::default();
    for (p, (page, categories)) in [(Page::Sprites, &g.sprites), (Page::Cg, &g.cg)].into_iter().enumerate() {
        let mut page_node = Skel { title: String::new(), page: Some(page), children: Vec::new() };
        for (c, category) in categories.iter().enumerate() {
            let mut cat = Skel { title: category.title.clone(), ..Default::default() };
            for (gi, group) in category.groups.iter().enumerate() {
                let mut grp = Skel { title: group.title.clone(), ..Default::default() };
                for (s, sub) in group.subs.iter().enumerate() {
                    grp.children.push(Skel { title: sub.title.clone(), ..Default::default() });
                    for layer in sub.pictures.iter().flat_map(|pic| &pic.layers) {
                        let here = [p, c, gi, s];
                        // 出现在好几处：留共同的那一段路（放在它们共同的上一层）。
                        plan.place(layer.image.to_lowercase(), &here);
                    }
                }
                cat.children.push(grp);
            }
            page_node.children.push(cat);
        }
        plan.skel.children.push(page_node);
    }
    plan
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gallery::{Category, Group, Layer, Picture, Sub};

    fn names(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| (*s).to_owned()).collect()
    }

    /// 树画成文字：`标题(成员数){子文件夹…}[直接成员…]`。
    fn show(n: &Node, names: &[String]) -> String {
        let folders: Vec<String> = n.folders.iter().map(|f| show(f, names)).collect();
        let members: Vec<&str> = n.members.iter().map(|&i| names[i].as_str()).collect();
        format!("{}({}){{{}}}[{}]", n.label(), n.count(), folders.join(" "), members.join(" "))
    }

    #[test]
    fn small_archives_stay_flat() {
        let n = names(&["a1.x", "a2.x", "b1.x", "b2.x"]);
        assert!(tree(&n, None, 4).is_none());
        // 超过上限但名字分不出组（各不相同的零散名字，每组不到 3 个）：也保持平铺。
        let n = names(&["q.x", "w.x", "e.x", "r.x", "t.x"]);
        assert!(tree(&n, None, 4).is_none());
    }

    #[test]
    fn groups_by_next_word_then_digits() {
        // 共同的开头是空的：按第一个单词分；不到 3 个的留在这一层。
        let n = names(&["tree_01.pic", "tree_02.pic", "tree_03.pic", "rock1.pic", "rock2.pic", "rock3.pic", "Rock4.pic", "sky.pic", "menu.cfg"]);
        let t = tree(&n, None, 5).unwrap();
        assert_eq!(show(&t, &n), "(9){rock(4){}[rock1.pic rock2.pic rock3.pic Rock4.pic] tree(3){}[tree_01.pic tree_02.pic tree_03.pic]}[sky.pic menu.cfg]");
        assert_eq!(t.all(), (0..9).collect::<Vec<_>>());
        assert_eq!((t.path_to(6), t.path_to(7), t.path_to(1), t.path_to(99)), (Some(vec![0]), Some(vec![]), Some(vec![1]), None));
    }

    #[test]
    fn long_numbers_split_digit_by_digit() {
        // 一个字母 + 6 位数字，共 400 个：共同的开头之后一位一位地分，直到每层不超过上限。
        let n: Vec<String> = (0..400).map(|i| format!("v{:06}.snd", i * 7)).collect();
        let t = tree(&n, None, 60).unwrap();
        // 每个成员只出现一次，一个不少。
        assert_eq!(t.all(), (0..400).collect::<Vec<_>>());
        fn check(n: &Node, max: usize, depth: usize) {
            assert!(n.members.len() <= max && depth < 6, "{} {}", n.title, n.members.len());
            n.folders.iter().for_each(|f| check(f, max, depth + 1));
        }
        check(&t, 60, 0);
        // 0..2793 → 共同的开头 "v00"，下一位是千位：v000… v001… v002…（停在数字中间，带省略号）。
        assert_eq!(t.folders.iter().map(|f| f.label()).collect::<Vec<_>>(), ["v000…", "v001…", "v002…"]);
        assert_eq!(t.folders[0].folders[0].label(), "v0000…");
        // 第 200 个是 v001400：一路进 v001… → v0014…。
        let path = t.path_to(200).unwrap();
        assert_eq!((t.folders[path[0]].label(), t.folders[path[0]].folders[path[1]].label()), ("v001…".to_owned(), "v0014…".to_owned()));
    }

    #[test]
    fn words_that_never_share_a_token_fall_back_to_letters() {
        // 每个名字都是一个各不相同的单词：按整词分不出组，改成一个字母一个字母地分。
        let n = names(&["apple", "apricot", "april", "apex", "banana", "band", "bank", "bar"]);
        let t = tree(&n, None, 3).unwrap();
        // a… 里再分也凑不出 3 个一组的，就不分了；b… 里 ban 开头的有 3 个，单独成组。
        assert_eq!(show(&t, &n), "(8){a…(4){}[apple apricot april apex] b…(4){ban…(3){}[banana band bank]}[bar]}[]");
    }

    fn pic(layers: &[&str]) -> Picture {
        Picture { name: layers.join(" + "), layers: layers.iter().map(|l| Layer { image: (*l).to_owned(), x: 0, y: 0 }).collect(), canvas: None, keyed: false }
    }

    fn sub(title: &str, pictures: Vec<Picture>) -> Sub {
        Sub { title: title.to_owned(), pictures }
    }

    #[test]
    fn images_follow_the_gallery() {
        // 立绘：一个人物两个身体，表情 f1 两个身体都用（放在人物那一层），f2 只配 body_b。
        // CG：一类一组；封面图 cover 立绘和 CG 里都出现（放在根上）。
        let gallery = Gallery {
            sprites: vec![Category {
                title: "Stand".into(),
                groups: vec![Group {
                    title: "Mio".into(),
                    subs: vec![
                        sub("body_a", vec![pic(&["body_a", "f1"]), pic(&["cover"])]),
                        sub("body_b", vec![pic(&["body_b", "f1"]), pic(&["body_b", "f2"])]),
                    ],
                }],
                other: false,
            }],
            cg: vec![
                Category {
                    title: "Event".into(),
                    groups: vec![Group { title: "ev".into(), subs: vec![sub("ev", vec![pic(&["ev1"]), pic(&["ev2"]), pic(&["cover"])])] }],
                    other: false,
                },
                Category {
                    title: "Unused".into(),
                    groups: vec![Group { title: "x".into(), subs: vec![sub("x", vec![pic(&["not_in_this_archive"])])] }],
                    other: false,
                },
            ],
        };
        let plan = plan(&gallery);
        let n = names(&["BODY_A.img", "body_b.img", "f1.img", "f2.img", "ev1.img", "ev2.img", "cover.img", "readme.txt"]);
        let t = tree(&n, Some(&plan), 2).unwrap();
        assert_eq!(
            show(&t, &n),
            // 只有一个子文件夹的层并掉（Stand · Mio；Event 下面的 ev / ev）；这个封包里没有成员的类（Unused）不出现。
            "(8){立绘 · Stand · Mio(4){body_a(1){}[BODY_A.img] body_b(2){}[body_b.img f2.img]}[f1.img] CG · Event · ev(2){}[ev1.img ev2.img]}[cover.img readme.txt]"
                .replace("立绘", tr!("立绘", "Sprites"))
        );
        assert_eq!(t.all(), (0..8).collect::<Vec<_>>());
        assert_eq!(t.path_to(3), Some(vec![0, 1]));
        // 小封包（不超过上限）有图库也不分。
        assert!(tree(&n, Some(&plan), 8).is_none());
        // 图库里一层成员太多时接着按名字分：20 张 shot_NN 都在同一个二级分组里。
        let many: Vec<String> = (0..20).map(|i| format!("shot_{}{i:02}", if i < 10 { "a" } else { "b" })).collect();
        let gallery = Gallery {
            sprites: vec![],
            cg: vec![Category {
                title: "All".into(),
                groups: vec![Group { title: "shot".into(), subs: vec![sub("shot", many.iter().map(|m| pic(&[m])).collect())] }],
                other: false,
            }],
        };
        let t = tree(&many, Some(&super::plan(&gallery)), 12).unwrap();
        // 整个封包只有这一类：根下面直接是它里面按名字分出的两组。
        assert_eq!(t.folders.iter().map(|f| (f.label(), f.count())).collect::<Vec<_>>(), [("shot_a".to_owned(), 10), ("shot_b".to_owned(), 10)]);
    }
}
