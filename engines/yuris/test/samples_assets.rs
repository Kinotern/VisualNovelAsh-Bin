//! 样本：框架的规则都读得出来，名字的解析率，各标签的字符串归成哪类。

use std::collections::{BTreeMap, BTreeSet};

use crate::eris;
use crate::expr;
use crate::flow::Class;
use crate::game::Game;
use crate::samples::{self, TempDir};

#[test]
#[ignore = "需要样本游戏（VNAB_YURIS_SAMPLES）"]
fn names_resolve() {
    for dir in samples::games() {
        let w = TempDir::new("names");
        let g = Game::open(Some(dir.clone()), Some(w.0.clone())).unwrap();
        let s = g.scripts(samples::read(&g)).unwrap();
        let e = &s.eris;
        println!(
            "{}: folders {} sprites {} voices {} music {} cg {} scenes {} names {} marks {:?} loose_first {} kinds {:?} repeat {:?}",
            dir.display(),
            e.folders.len(),
            e.sprites.len(),
            e.voices.len(),
            e.music.len(),
            e.cg_groups.len(),
            e.scenes.len(),
            e.names.len(),
            e.marks,
            g.assets.loose_first,
            e.kinds,
            e.repeat_param,
        );
        println!("   {:?}", e.channels);
        assert!(e.problems.is_empty(), "{:?}", e.problems);
        // 标签和形参 → 用到几处、找到几处、没找到的。
        let mut stat: BTreeMap<String, (usize, usize, BTreeSet<String>)> = BTreeMap::new();
        for (_, script) in &s.scripts {
            for (_, inst, _, args) in script.each() {
                let Some(c) = eris::call(script, &s.commands, inst.op, args, s.cp).unwrap() else { continue };
                for (param, name, found) in e.uses(&g.assets, &s.flow, &c) {
                    let t = stat.entry(format!("{} {param}", c.label)).or_default();
                    t.0 += 1;
                    t.1 += usize::from(found.is_some());
                    if found.is_none() {
                        t.2.insert(name);
                    }
                }
            }
        }
        for (k, (n, ok, bad)) in stat {
            println!("   {k}: {ok}/{n} 例 {:?}", bad.iter().take(6).collect::<Vec<_>>());
        }
    }
}

/// 各处字符串归成哪类（按命令、标签、形参汇总），供人看。
#[test]
#[ignore = "需要样本游戏（VNAB_YURIS_SAMPLES）"]
fn strings_are_classified() {
    for dir in samples::games() {
        let w = TempDir::new("classes");
        let g = Game::open(Some(dir.clone()), Some(w.0.clone())).unwrap();
        let s = g.scripts(samples::read(&g)).unwrap();
        let mut stat: BTreeMap<(Class, String), (usize, BTreeSet<String>)> = BTreeMap::new();
        for (id, script) in &s.scripts {
            for (_, inst, first, args) in script.each() {
                let name = s.commands.name(inst.op).unwrap();
                if matches!(name, "WORD" | "_") {
                    continue;
                }
                let label = eris::call(script, &s.commands, inst.op, args, s.cp).unwrap().map(|c| c.label).unwrap_or_default();
                for (k, a) in args.iter().enumerate().filter(|(k, a)| crate::asm::has_data(name, *k, a)) {
                    let param = s.commands.param(inst.op, a.id as u8).map(|p| p.name.clone()).unwrap_or_default();
                    for (m, inner) in expr::strings(script.value(a).unwrap()).into_iter().enumerate() {
                        let text = vnab_core::encoding::decode(inner, s.cp);
                        let class = s.flow.class(*id, first + k, m);
                        if text.trim().is_empty() || (class == Class::Keep && text.is_ascii()) {
                            continue;
                        }
                        let t = stat.entry((class, format!("{name} {label} {param}"))).or_default();
                        t.0 += 1;
                        if t.1.len() < 5 {
                            t.1.insert(text);
                        }
                    }
                }
            }
        }
        println!("{}", dir.display());
        for class in [Class::Text, Class::Unknown, Class::Keep] {
            let mut list: Vec<_> = stat.iter().filter(|(k, _)| k.0 == class).collect();
            list.sort_by_key(|(_, v)| std::cmp::Reverse(v.0));
            println!("  {class:?}: {} 处", list.iter().map(|x| x.1.0).sum::<usize>());
            for ((_, k), (n, ex)) in list.into_iter().take(40) {
                println!("     {n:>6} {k} {ex:?}");
            }
        }
    }
}
