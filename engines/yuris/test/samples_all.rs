//! 样本：识别之外的整条流水线——译文往返、回封、浏览预览、图库、移植导出。

use std::collections::{BTreeMap, HashSet};

use vnab_core::Task;
use vnab_core::browse::{Item, ItemKind, Loc};
use vnab_core::encoding::Codepage;
use vnab_core::engine::{Gallery as _, Game as _};

use crate::browse::YurisGame;
use crate::game::Game;
use crate::msg;
use crate::samples::{self, TempDir};
use crate::viewer::Viewer;
use crate::ypf::Archive;

/// 每个脚本的译文导出再原样回注，脚本不变；写成 GBK 时标签名、资源名的字节不变。
#[test]
#[ignore = "需要样本游戏（VNAB_YURIS_SAMPLES）"]
fn messages_round_trip() {
    for g in samples::games() {
        let w = TempDir::new("msg");
        let g = Game::open(Some(g), Some(w.0.clone())).unwrap();
        let s = g.scripts(samples::read(&g)).unwrap();
        let mut kinds: BTreeMap<&str, usize> = BTreeMap::new();
        let (mut files, mut gbk, mut bad) = (0, 0, 0);
        for (id, script) in &s.scripts {
            let id = *id;
            let cx = s.message(id);
            let labels = s.labels_of(id);
            let points: Vec<u32> = labels.iter().map(|l| l.0).collect();
            let Some(text) = msg::export(script, &cx, &points, "x").unwrap_or_else(|e| panic!("{id}: {e:#}")) else { continue };
            files += 1;
            for e in msg::entries(script, &cx, &points).unwrap() {
                *kinds.entry(e.kind.tag()).or_default() += 1;
            }
            let r = msg::import(script, &cx, &labels, &text, None).unwrap_or_else(|e| panic!("{id}: {e:#}"));
            assert_eq!((r.changed, &r.assembled.script), (0, script), "{id}");
            match msg::import(script, &cx, &labels, &text, Some(Codepage::Gb18030)) {
                Ok(r) => {
                    gbk += 1;
                    // 标签参数的字节都没变。
                    for ((_, x, _, p), (_, _, _, q)) in script.each().zip(r.assembled.script.each()) {
                        if s.commands.name(x.op) == Some("GOSUB") {
                            assert_eq!(p.first().and_then(|v| script.value(v)), q.first().and_then(|v| r.assembled.script.value(v)), "{id}");
                        }
                    }
                }
                Err(e) => {
                    bad += 1;
                    println!("   {id}: {e:#}");
                }
            }
        }
        println!("{} files {files} {kinds:?} gb18030 ok {gbk} bad {bad} cp {}", g.root.display(), s.cp.name());
    }
}

/// 脚本都按清单里的源文件路径列出来：每个脚本在封包视图和虚拟路径视图里各出现一次，文本文件名不重复、能当文件名。
#[test]
#[ignore = "需要样本游戏（VNAB_YURIS_SAMPLES）"]
fn scripts_are_listed_by_source() {
    use std::collections::HashSet;
    use vnab_core::browse::{Item, Loc};
    use vnab_core::engine::Game as _;
    for dir in samples::games() {
        let y = crate::browse::YurisGame::open(&dir).unwrap();
        let (g, s) = (&y.game, samples::settings(&y.game));
        let walk = |top: Vec<Item>| {
            let (mut stack, mut out) = (top, Vec::new());
            while let Some(i) = stack.pop() {
                match i.count {
                    Some(_) => stack.extend(y.children(&i.loc, &s).unwrap()),
                    None => out.push((i.loc.raw_name(), i.loc.name())),
                }
            }
            out
        };
        let is_script = |raw: &str| crate::assets::script_id(&format!("ysbin\\{raw}")).is_some();
        let top = y.children(&Loc::Path(dir.clone()), &s).unwrap().remove(0);
        let merged: Vec<(String, String)> = walk(y.children(&top.loc, &s).unwrap()).into_iter().filter(|x| is_script(&x.0)).collect();
        assert_eq!(merged.len(), g.assets.members().keys().filter(|n| crate::assets::script_id(n).is_some()).count());
        assert_eq!(merged.iter().map(|x| &x.0).collect::<HashSet<_>>().len(), merged.len());
        let named = merged.iter().filter(|(raw, name)| !name.ends_with(raw.as_str())).count();
        println!("{}: {} 个脚本，{named} 个有源文件路径，例 {:?}", dir.display(), merged.len(), merged.first().unwrap());
        assert_eq!(named, merged.len());
        for (a, arc) in g.assets.archives.iter().enumerate() {
            let p = g.sources(Some(a)).unwrap();
            let all = walk(y.children(&Loc::Path(arc.path.clone()), &s).unwrap());
            assert_eq!(all.len(), arc.index.entries.len(), "{}", arc.name());
            let texts: Vec<String> = arc.index.entries.iter().map(|e| p.text(e.path())).filter(|t| !t.ends_with(".ybn.txt")).collect();
            let set: HashSet<String> = texts.iter().map(|t| t.to_lowercase()).collect();
            assert_eq!(set.len(), texts.len(), "{}", arc.name());
        }
    }
}

/// 不太大的封包：不改回封逐字节相同；改一个成员后其余不变。
#[test]
#[ignore = "需要样本游戏（VNAB_YURIS_SAMPLES）"]
fn repack_is_exact() {
    for g in samples::games() {
        for p in samples::archives(&g) {
            if std::fs::metadata(&p).unwrap().len() > 80_000_000 {
                continue;
            }
            let t = TempDir::new("repack");
            let a = Archive::open(&p).unwrap();
            let out = t.0.join("same.ypf");
            a.repack(&BTreeMap::new(), &out).unwrap();
            assert!(std::fs::read(&p).unwrap() == std::fs::read(&out).unwrap(), "{}", p.display());
            let mut new = a.read(0).unwrap();
            new.extend(b"changed");
            let out = t.0.join("new.ypf");
            a.repack(&BTreeMap::from([(0, new.clone())]), &out).unwrap();
            let b = Archive::open(&out).unwrap();
            assert_eq!(b.read(0).unwrap(), new);
            for i in 1..a.index.entries.len().min(300) {
                assert!(a.stored(i).unwrap() == b.stored(i).unwrap() && a.tail(i).unwrap() == b.tail(i).unwrap() && b.verify(i).unwrap());
            }
            println!("{} ok", p.display());
        }
    }
}

/// 浏览：每个目录挑几个成员预览，全都打得开。
#[test]
#[ignore = "需要样本游戏（VNAB_YURIS_SAMPLES）"]
fn previews_open() {
    let task = Task::silent();
    for dir in samples::games() {
        let g = YurisGame::open(&dir).unwrap();
        let s = samples::settings(&g.game);
        let top = g.children(&Loc::Path(dir.clone()), &s).unwrap();
        let mut stack: Vec<Item> = top.into_iter().filter(|i| i.kind == ItemKind::Group || i.name == "pac").collect();
        let (mut seen, mut kinds): (usize, BTreeMap<String, usize>) = (0, BTreeMap::new());
        while let Some(it) = stack.pop() {
            let mut files = 0;
            for c in g.children(&it.loc, &s).unwrap() {
                if c.kind == ItemKind::File {
                    files += 1;
                    if files <= 3 {
                        let p = g.load(&c.loc, &s, &task).unwrap_or_else(|e| panic!("{}: {e:#}", c.name));
                        assert!(!p.notes.iter().any(|n| n.contains("校验不对") || n.contains("mismatch")), "{}", c.name);
                        seen += 1;
                        *kinds.entry(p.info.split(" · ").next().unwrap_or_default().to_owned()).or_default() += 1;
                    }
                } else {
                    stack.push(c);
                }
            }
        }
        println!("{}: {seen} {kinds:?}", dir.display());
    }
}

/// YCG：每个封包抽一部分，解开、编回、再解开，像素不变。
#[test]
#[ignore = "需要样本游戏（VNAB_YURIS_SAMPLES）"]
fn ycg_round_trip() {
    use crate::images;
    for dir in samples::games() {
        let mut methods: BTreeMap<u8, usize> = BTreeMap::new();
        for p in samples::archives(&dir) {
            let a = Archive::open(&p).unwrap();
            let list: Vec<usize> = (0..a.index.entries.len()).filter(|&i| a.head(i, 4).unwrap() == b"YCG\0").collect();
            for &i in list.iter().step_by(list.len() / 200 + 1) {
                let b = a.read(i).unwrap();
                let pic = images::decode(&b).unwrap_or_else(|e| panic!("{}: {e:#}", a.entry(i).unwrap().path()));
                assert_eq!(images::decode(&images::encode_like(&pic, &b).unwrap()).unwrap(), pic);
                *methods.entry(b[16]).or_default() += 1;
            }
        }
        println!("{}: YCG 方法 → 个数 {methods:?}", dir.display());
    }
}

/// 图库：分类有内容、每组画得出来。
#[test]
#[ignore = "需要样本游戏（VNAB_YURIS_SAMPLES）"]
fn galleries() {
    let task = Task::silent();
    for dir in samples::games() {
        let g = Game::open(Some(dir.clone()), None).unwrap();
        let v = Viewer::load(&g, samples::read(&g)).unwrap();
        let index = v.index();
        println!("{}", dir.display());
        for grp in &index {
            let (group, items) = (&grp.name, &grp.items);
            println!("   {group}: {} 项 例 {:?}", items.len(), items.iter().take(4).map(|i| &i.label).collect::<Vec<_>>());
            if let Some(k) = items.first().map(|i| &i.key) {
                v.render(k, "0", &task).unwrap();
                assert!(v.info(k, "0").is_some());
            }
        }
        let kinds: HashSet<String> = index.iter().map(|g| format!("{:?}", g.shelf)).collect();
        assert!(kinds.len() >= 2, "{kinds:?}");
    }
}

/// 存档：解析、写回逐字节相同；导出再原样导入没有变化；改一个变量后还读得开，内存存档的总长规则匹配。
#[test]
#[ignore = "需要样本游戏（VNAB_YURIS_SAMPLES）"]
fn saves_round_trip() {
    use crate::save::{Body, Save, Values};
    for dir in samples::games() {
        for f in std::fs::read_dir(dir.join("save")).into_iter().flatten().flatten().map(|e| e.path()) {
            if crate::game::ext_of(&crate::game::file_name(&f)) != "sd" {
                continue;
            }
            let b = std::fs::read(&f).unwrap();
            // 455、462 版的存档是版本 192，没有核实过。
            if b.get(4..8) == Some(&192u32.to_le_bytes()) {
                assert!(Save::parse(&b).is_err());
                continue;
            }
            let s = Save::parse(&b).unwrap_or_else(|e| panic!("{}: {e:#}", f.display()));
            assert!(s.build().unwrap() == b);
            let vars = s.variables();
            for (p, _, v) in &vars {
                assert!(v.is_ok(), "{} {p}: {:?}", f.display(), v.as_ref().err());
            }
            let mut codecs: BTreeMap<String, usize> = BTreeMap::new();
            for x in &s.blocks {
                match &x.body {
                    Body::Variable(p) => *codecs.entry(format!("var {:?}", p.open().unwrap().1)).or_default() += 1,
                    Body::Image(p) => *codecs.entry(format!("img {:?}", p.open().unwrap().1)).or_default() += 1,
                    _ => {}
                }
            }
            let t = TempDir::new("save");
            s.export(&t.0, Codepage::Cp932).unwrap();
            let mut same = s.clone();
            assert_eq!(same.import(&t.0).unwrap(), 0, "{}", f.display());
            // 改第一个整数变量。
            let text = s.to_text(Codepage::Cp932).unwrap();
            let mut new = s.clone();
            if let Some((p, _, Ok(v))) = vars.iter().find(|(_, _, v)| v.as_ref().is_ok_and(|v| matches!(v.values, Values::Int(_)))) {
                let key = if v.dims.is_empty() { "value".to_owned() } else { vec!["0"; v.dims.len()].join(",") };
                // 这个变量的 values 表第一行换掉。
                let at = text
                    .find(&format!(
                        "path = \"{p}\"
"
                    ))
                    .unwrap();
                let from = at
                    + text[at..]
                        .find(
                            "[var.values]
",
                        )
                        .unwrap()
                    + "[var.values]
"
                    .len();
                let end = text[from..]
                    .find(
                        "
[[var]]",
                    )
                    .map_or(text.len(), |n| from + n);
                let kept: String = text[from..end]
                    .lines()
                    .filter(|l| !l.starts_with(&format!("\"{key}\" =")))
                    .map(|l| {
                        format!(
                            "{l}
"
                        )
                    })
                    .collect();
                let edited = format!(
                    "{}\"{key}\" = 123456
{kept}{}",
                    &text[..from],
                    &text[end..]
                );
                assert_eq!(new.read_text(&edited).unwrap(), 1);
                let back = Save::parse(&new.build().unwrap()).unwrap();
                assert!(back.to_text(Codepage::Cp932).unwrap().contains("123456"));
            }
            println!(
                "{} blocks {} vars {} pics {} mem {} {codecs:?} text {}",
                f.display(),
                s.blocks.len(),
                vars.len(),
                s.pictures().len(),
                s.slots().len(),
                text.len()
            );
            s.check_totals().unwrap_or_else(|e| panic!("{}: {e:#}", f.display()));
        }
    }
}

/// 移植导出带资源：封包最小的一个游戏（全部图片转成 PNG、声音原样），0 项失败。
#[test]
#[ignore = "需要样本游戏（VNAB_YURIS_SAMPLES）"]
fn port_exports_resources() {
    let size = |d: &std::path::PathBuf| samples::archives(d).iter().map(|p| std::fs::metadata(p).map_or(0, |m| m.len())).sum::<u64>();
    let dir = samples::games().into_iter().min_by_key(size).unwrap();
    let t = TempDir::new("port-res");
    let g = Game::open(Some(dir.clone()), Some(t.0.clone())).unwrap();
    let task = Task::silent();
    let r = crate::port::export(&g, &t.0.join("port"), &vnab_core::port::PortOptions::default(), samples::read(&g), &task)
        .unwrap_or_else(|e| panic!("{}: {e:#}", dir.display()));
    let errors: Vec<String> = task.errors().iter().take(5).map(|e| format!("{} {}", e.item, e.error)).collect();
    assert!(errors.is_empty(), "{}: {errors:?}", dir.display());
    println!("{}: {r}", dir.display());
    // 运行时的表：标签名的原字节解回来就是名字，个数、变量数和游戏的表一样；每个脚本都有 ir/。
    let s = g.scripts(samples::read(&g)).unwrap();
    let ext = |f: &str| -> toml::Table { toml::from_str(&std::fs::read_to_string(t.0.join("port/ext/yuris").join(f)).unwrap()).unwrap() };
    let labels = ext("labels.toml");
    let labels = labels["label"].as_array().unwrap();
    assert_eq!(labels.len(), s.labels.len());
    for l in labels {
        let raw = crate::io::unhex(l["bytes"].as_str().unwrap()).unwrap();
        assert_eq!(vnab_core::encoding::decode(&raw, s.cp), l["name"].as_str().unwrap());
    }
    let vars = ext("variables.toml");
    assert_eq!((vars["variable"].as_array().unwrap().len(), vars["count"].as_integer()), (s.variables.len(), Some(i64::from(s.var_count))));
    let commands = ext("commands.toml");
    assert_eq!(commands["command"].as_array().unwrap().len(), s.commands.list.len());
    for x in ext("scripts.toml")["script"].as_array().unwrap() {
        assert!(t.0.join("port/ir").join(format!("{}.toml", x["script"].as_str().unwrap())).is_file(), "{x}");
    }
    println!("  exe：{}", ext("exe.toml")["exe"]);
}

/// 移植导出（不写资源文件）。
#[test]
#[ignore = "需要样本游戏（VNAB_YURIS_SAMPLES）"]
fn port_exports() {
    for dir in samples::games() {
        let t = TempDir::new("port");
        let g = Game::open(Some(dir.clone()), Some(t.0.clone())).unwrap();
        let o = vnab_core::port::PortOptions { resources: false, ir: false, ..Default::default() };
        let out = t.0.join("port");
        let task = Task::silent();
        let r = crate::port::export(&g, &out, &o, samples::read(&g), &task).unwrap_or_else(|e| panic!("{}: {e:#}", dir.display()));
        let errors: Vec<String> = task.errors().iter().take(5).map(|e| format!("{} {}", e.item, e.error)).collect();
        assert!(errors.is_empty(), "{}: {errors:?}", dir.display());
        // 统计：各种事件、带 core 的、{native:…} 文字、unresolved。
        let mut ops: BTreeMap<String, usize> = BTreeMap::new();
        let mut core = 0;
        let mut stack = vec![out.join("scenes")];
        while let Some(d) = stack.pop() {
            for e in std::fs::read_dir(&d).unwrap().flatten() {
                let p = e.path();
                if p.is_dir() {
                    stack.push(p);
                    continue;
                }
                let s: vnab_core::port::Scene = toml::from_str(&std::fs::read_to_string(&p).unwrap()).unwrap();
                for e in &s.events {
                    *ops.entry(e["op"].as_str().unwrap().to_owned()).or_default() += 1;
                    core += usize::from(e.get("core").and_then(toml::Value::as_bool) == Some(true));
                }
            }
        }
        let text = std::fs::read_dir(out.join("text")).unwrap().flatten().map(|e| std::fs::read_to_string(e.path()).unwrap()).collect::<String>();
        let natives = text.lines().filter(|l| l.contains("{native:")).count();
        let unresolved = std::fs::read_to_string(out.join("resources/index.toml")).unwrap().matches("[[unresolved]]").count();
        println!("{}: {r}\n  {ops:?}\n  core {core}，文字里有 {{native:…}} 的 {natives} 条，unresolved {unresolved}", dir.display());
    }
}
