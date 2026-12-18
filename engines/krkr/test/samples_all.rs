//! 样本：成员名都能当文件名、图库抽着拼、剧本导出再导入不变、工具和命令对得上。

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Instant;

use rayon::prelude::*;
use vnab_core::Task;
use vnab_core::engine::Gallery as _;

use crate::game::Game;
use crate::msg::Source;
use crate::viewer::Viewer;
use crate::{cmd, ops, samples};

fn open(g: &std::path::Path, t: &samples::TempDir) -> Arc<Game> {
    let start = Instant::now();
    let game = Game::open(Some(g.to_path_buf()), Some(t.0.clone())).unwrap();
    println!("{} 打开 {:.1} 秒 {:?}", g.display(), start.elapsed().as_secs_f64(), game.notes);
    Arc::new(game)
}

#[test]
#[ignore = "需要样本游戏（VNAB_KRKR_SAMPLES）"]
fn member_names_are_files() {
    let t = samples::TempDir::new("names");
    let mut bad = Vec::new();
    for g in samples::games() {
        let game = open(&g, &t);
        for a in &game.archives {
            let mut seen: HashMap<String, &str> = HashMap::new();
            for e in a.entries.iter().filter(|e| !e.notice) {
                match cmd::member_path(std::path::Path::new("x"), &e.name) {
                    Ok(p) => {
                        // 不同名的成员不能落到同一个文件。
                        let old = seen.insert(p.display().to_string().to_lowercase(), &e.name);
                        if let Some(old) = old.filter(|o| crate::xp3::normal(o) != crate::xp3::normal(&e.name)) {
                            bad.push(format!("{}: {old} / {}", a.name(), e.name));
                        }
                    }
                    Err(err) => bad.push(format!("{}: {err}", a.name())),
                }
            }
        }
    }
    assert!(bad.is_empty(), "{bad:#?}");
}

#[test]
#[ignore = "需要样本游戏（VNAB_KRKR_SAMPLES）"]
fn galleries_render() {
    let t = samples::TempDir::new("gallery");
    let mut failed = Vec::new();
    for g in samples::games() {
        let game = open(&g, &t);
        let start = Instant::now();
        let v = Viewer::new(&game).unwrap();
        let index = v.index();
        println!("   图库 {:.1} 秒", start.elapsed().as_secs_f64());
        let mut all = Vec::new();
        for grp in &index {
            let (group, items) = (&grp.name, &grp.items);
            let n: usize = items.iter().map(|i| v.variants(&i.key).len()).sum();
            println!("   {group}：{} 项 {n} 张，如 {:?}", items.len(), items.iter().take(3).map(|i| i.label.as_str()).collect::<Vec<_>>());
            let mut list: Vec<(String, String, String)> = Vec::new();
            for it in items {
                let (key, label) = (&it.key, &it.label);
                list.extend(v.variants(key).into_iter().map(|x| (key.clone(), x.0, format!("{group} {label} {}", x.1))));
            }
            let step = list.len().div_ceil(40).max(1);
            all.extend(list.into_iter().step_by(step));
        }
        assert!(!all.is_empty(), "{}：图库是空的", g.display());
        let bad: Vec<String> = all
            .par_iter()
            .filter_map(|(key, variant, label)| match v.render(key, variant, &Task::silent()) {
                Ok(f) => (f[0].pixels.iter().skip(3).step_by(4).all(|a| *a == 0) && f[0].width > 64).then(|| format!("空白：{label}")),
                Err(e) => Some(format!("{label}：{e:#}")),
            })
            .collect();
        println!("   拼了 {} 张，{} 张有问题，{:.1} 秒", all.len(), bad.len(), start.elapsed().as_secs_f64());
        failed.extend(bad);
    }
    println!("{failed:#?}");
    assert!(failed.iter().all(|f| f.starts_with("空白")), "{failed:#?}");
}

#[test]
#[ignore = "需要样本游戏（VNAB_KRKR_SAMPLES）"]
fn messages_round_trip() {
    let t = samples::TempDir::new("msg");
    let mut failed = Vec::new();
    for g in samples::games() {
        let game = open(&g, &t);
        let (mut files, mut lines) = (0, 0);
        for a in &game.archives {
            let done: Vec<Result<usize, String>> = (0..a.entries.len())
                .into_par_iter()
                .filter_map(|i| {
                    let e = &a.entries[i];
                    if e.notice || a.scheme.is_none() || !ops::is_script(ops::detect_member(&e.name, &a.head(i, 64).ok()?)) {
                        return None;
                    }
                    let check = || -> anyhow::Result<usize> {
                        let b = a.read(i)?;
                        let Some(s) = Source::open(&e.name, &b, None, &|| game.world())? else { return Ok(0) };
                        let Some(text) = s.export(&e.name) else { return Ok(0) };
                        anyhow::ensure!(s.import(&text, None)?.is_none(), "没改却变了");
                        // 接起来的条目写回去还是原来的样子；没有被切断的。
                        if let Source::Ks { text: source, entries } = &s {
                            for x in entries {
                                if let Some(r) = &x.span {
                                    let (old, new) = (&source.text[r.clone()], x.source(&x.text));
                                    anyhow::ensure!(old.replace("\r\n", "\n") == new.replace("\r\n", "\n"), "写回不同：{old} {new}");
                                }
                            }
                            let torn = vnab_kit::pairs::torn(&text);
                            anyhow::ensure!(torn.is_empty(), "像是被切断：{torn:?}");
                        }
                        Ok(s.lines().len())
                    };
                    let seen = check();
                    Some(seen.map_err(|err| format!("{} {}：{err:#}", a.name(), e.name)))
                })
                .collect();
            for d in done {
                match d {
                    Ok(n) => {
                        files += usize::from(n > 0);
                        lines += n;
                    }
                    Err(e) => failed.push(e),
                }
            }
        }
        println!("   {files} 个剧本 {lines} 条");
    }
    assert!(failed.is_empty(), "{failed:#?}");
}

#[test]
#[ignore = "需要样本游戏（VNAB_KRKR_SAMPLES）"]
fn sounds_decode() {
    let t = samples::TempDir::new("sound");
    let mut failed = Vec::new();
    for g in samples::games() {
        let game = open(&g, &t);
        let mut kinds: HashMap<String, usize> = HashMap::new();
        for a in game.archives.iter().filter(|a| a.scheme.is_some()) {
            let step = a.entries.len().div_ceil(60).max(1);
            for i in (0..a.entries.len()).step_by(step) {
                let k = ops::detect_member(&a.entries[i].name, &a.head(i, 64).unwrap());
                let b = match k {
                    ops::Kind::Ogg | ops::Kind::Opus | ops::Kind::Wav => a.read(i).unwrap(),
                    _ => continue,
                };
                let r = if k == ops::Kind::Wav { vnab_media::audio::decode_wav(&b).map(|x| x.0) } else { vnab_media::audio::decode(&b) };
                match r {
                    Ok(s) if s.seconds() > 0.0 => *kinds.entry(format!("{k:?}")).or_default() += 1,
                    Ok(_) => failed.push(format!("{} {}：空的", a.name(), a.entries[i].name)),
                    Err(e) => failed.push(format!("{} {}：{e:#}", a.name(), a.entries[i].name)),
                }
            }
        }
        println!("   {kinds:?}");
    }
    assert!(failed.is_empty(), "{failed:#?}");
}

#[test]
#[ignore = "需要样本游戏（VNAB_KRKR_SAMPLES）"]
fn movies_open() {
    let t = samples::TempDir::new("movie");
    let mut failed = Vec::new();
    for g in samples::games() {
        let game = open(&g, &t);
        let mut n = 0;
        for a in game.archives.iter().filter(|a| a.scheme.is_some()) {
            let list: Vec<usize> = (0..a.entries.len()).filter(|&i| a.head(i, 64).is_ok_and(|h| ops::detect(&h) == ops::Kind::Video)).take(4).collect();
            for i in list {
                let source = vnab_core::browse::MovieSource::Bytes(Arc::new(a.read(i).unwrap()));
                let first = vnab_media::video::open_source(&source).and_then(|s| vnab_media::video::Decoder::open(s, 48_000, 2)).and_then(|mut d| {
                    while let Some(item) = d.next_item()? {
                        if matches!(item, vnab_media::video::Item::Video { .. }) {
                            return Ok(true);
                        }
                    }
                    Ok(false)
                });
                match first {
                    Ok(true) => n += 1,
                    other => failed.push(format!("{} {}：{other:?}", a.name(), a.entries[i].name)),
                }
            }
        }
        println!("   {n} 个影片");
    }
    assert!(failed.is_empty(), "{failed:#?}");
}

#[test]
#[ignore = "installed Sanoba Witch via VNAB_KRKR_AUDIT_GAME; all stand definitions and portrait endpoints"]
fn sanoba_stands_and_portraits() -> anyhow::Result<()> {
    use anyhow::{Context, ensure};
    let root = std::path::PathBuf::from(std::env::var_os("VNAB_KRKR_AUDIT_GAME").context("game")?);
    let temp = samples::TempDir::new("sanoba-stand");
    let game = open(&root, &temp);
    let mut expected = std::collections::BTreeSet::new();
    let mut definitions = 0;
    let mut poses = 0;
    for (name, (a, i)) in game.members() {
        if crate::game::ext_of(name) != "stand" {
            continue;
        }
        let bytes = game.archive(a)?.read(i)?;
        let text = crate::text::decode(&bytes, game.encoding)?.text;
        let entries = crate::sinfo::stand_entries(&text).with_context(|| name.to_owned())?;
        expected.extend(entries.iter().map(|entry| entry.filename.clone()));
        poses += entries.len();
        definitions += 1;
        println!("STAND {name} poses={}", entries.len());
    }
    ensure!(definitions >= 11, "incomplete Sanoba stand coverage");
    let viewer = Viewer::new(&game)?;
    let mut rendered = 0;
    let mut characters = 0;
    let mut visited = std::collections::BTreeSet::new();
    for group in viewer.index().into_iter().filter(|g| g.shelf == vnab_core::engine::Shelf::Sprite) {
        for item in group.items {
            let base = item.label.split(" · ").next().unwrap_or_default().trim().trim_end_matches(".pimg").to_lowercase();
            let Some(pose) = expected.iter().find(|pose| base.ends_with(pose.as_str())) else { continue };
            visited.insert(pose.clone());
            characters += 1;
            let variants = viewer.variants(&item.key);
            ensure!(!variants.is_empty(), "no variants for {}", item.label);
            for (variant, _) in variants.first().into_iter().chain(variants.last()).collect::<std::collections::BTreeSet<_>>() {
                let frame = match viewer.thumb(&item.key, variant, 256)? {
                    Some(frame) => frame,
                    None => viewer.render(&item.key, variant, &Task::silent())?.into_iter().next().context("empty portrait")?,
                };
                frame.check()?;
                ensure!(frame.pixels.chunks_exact(4).any(|p| p[3] != 0), "empty portrait {} {variant}", item.label);
                rendered += 1;
            }
        }
    }
    ensure!(rendered > 0, "no portraits rendered");
    ensure!(visited == expected, "unvisited declared poses: {:?}", expected.difference(&visited).collect::<Vec<_>>());
    println!("SAN OBA PASS definitions={definitions} poses={poses} items={characters} rendered={rendered}");
    Ok(())
}
