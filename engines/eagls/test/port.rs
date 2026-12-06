//! 移植数据包：小的假游戏导出后各个表读得回来、合 v2 的规定；起始场景、源语言的错误路径；
//! 样本游戏全部导出（不带资源，第一个带资源），核对场景数、台词数、IR 文件数，统计 native、core、{native:…}、unresolved。

use super::*;
use std::collections::BTreeMap;
use vnab_core::port::Scene;

/// 目录下全部 `.toml`（递归），都要能解析。
fn tomls(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        for e in std::fs::read_dir(&d).into_iter().flatten().flatten() {
            let p = e.path();
            if p.is_dir() {
                stack.push(p);
            } else if p.extension().is_some_and(|x| x == "toml") {
                out.push(p);
            }
        }
    }
    out
}

fn parse_all(dir: &Path) -> usize {
    let files = tomls(dir);
    for f in &files {
        let text = std::fs::read_to_string(f).unwrap();
        toml::from_str::<toml::Table>(&text).unwrap_or_else(|e| panic!("{}: {e}", f.display()));
    }
    files.len()
}

fn count(dir: &Path, sub: &str) -> usize {
    tomls(&dir.join(sub)).len()
}

fn read(p: &Path) -> toml::Table {
    toml::from_str(&std::fs::read_to_string(p).unwrap()).unwrap()
}

/// 假游戏：脚本封包里放 `scripts`（成员名, 正文）。
fn game_with(tag: &str, scripts: &[(&str, &[u8])]) -> (crate::samples::TempDir, Game) {
    let t = crate::browse::tests::make_game(tag);
    let keys = crate::crypt::Keys::default();
    let members: Vec<(String, Vec<u8>)> =
        scripts.iter().map(|(n, b)| ((*n).to_owned(), Script { body: b.to_vec(), tail: [0, 0x3A], labels: None }.build(&keys.data).unwrap())).collect();
    crate::pak::create(&members, crate::pak::Layout::Long, 10000, 7, &t.0.join("Script/SC.idx"), &keys.index).unwrap();
    std::fs::create_dir_all(t.0.join("Wave")).unwrap();
    std::fs::write(t.0.join("Wave/bgm01.ogg"), b"OggS\0\x02rest").unwrap();
    let g = Game::open(Some(t.0.clone()), None, None).unwrap();
    (t, g)
}

fn events(out: &Path, scene: &str) -> Vec<toml::Table> {
    let s: Scene = toml::from_str(&std::fs::read_to_string(out.join(format!("scenes/{scene}.toml"))).unwrap()).unwrap();
    s.events
}

fn ops(ev: &[toml::Table]) -> Vec<&str> {
    ev.iter().filter_map(|e| e["op"].as_str()).collect()
}

#[test]
fn small_game_exports() {
    let _ui = crate::UI_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let body: &[u8] = b"$start\r\n100(\"bgm01\",1,0,0,0)\r\n#\x88\xa2=v001\r\n&1\"\x82\xa0(e)\x82\xa2\"\r\n52(\"_a\",\"x\")_b=5,\r\n41(\"end\",\"b02.dat\")\r\n41(\"start\",0)\r\n%";
    let (_t, g) = game_with("port", &[("a01.dat", body), ("IniScriptPri.dat", b"$top\r\n42(\"start\",\"a01.dat\")\r\n%")]);
    let out = crate::samples::TempDir::new("port-out");
    let task = Task::silent();
    let summary = export(&g, &out.0, &PortOptions::default(), Codepage::Cp932, &task).unwrap();
    assert!(summary.contains("1"), "{summary}");
    assert!(parse_all(&out.0) >= 8);
    let m = read(&out.0.join("manifest.toml"));
    assert_eq!(m["package"]["version"].as_integer(), Some(2));
    assert_eq!(m["source"]["engine"].as_str(), Some("eagls"));
    assert_eq!(m["source"]["entry"].as_str(), Some("IniScriptPri"));
    assert_eq!(m["source"]["title"].as_str(), Some("テスト"));
    assert_eq!(m["screen"]["width"].as_integer(), Some(800));
    assert_eq!(m["text"]["source_lang"].as_str(), Some("ja"));
    let ev = events(&out.0, "a01");
    assert_eq!(ops(&ev), ["label", "music", "line", "set", "set", "native", "goto", "end"]);
    assert_eq!(ev[1]["resource"].as_str(), Some("wave/bgm01"));
    assert_eq!(ev[1]["loop"].as_bool(), Some(true));
    // 找不到的脚本：native（不带 core），记进 unresolved；文件写 0 是本场景。
    assert!(!ev[5].contains_key("core"));
    assert_eq!(ev[6]["target"].as_str(), Some("a01:start"));
    assert_eq!(events(&out.0, "IniScriptPri")[1]["target"].as_str(), Some("a01:start"));
    let text = read(&out.0.join("text/ja.toml"));
    assert_eq!(text["lines"]["m:a01:0"].as_str(), Some("あ\nい"));
    let dialogue = std::fs::read_to_string(out.0.join("dialogue.toml")).unwrap();
    assert!(dialogue.contains("speaker = \"阿\""), "{dialogue}");
    // 语音 v001 游戏里没有：记进 unresolved，台词不写 voices。
    let index = std::fs::read_to_string(out.0.join("resources/index.toml")).unwrap();
    assert!(index.contains("ref = \"v001\"") && index.contains("ref = \"b02.dat:end\"") && index.contains("kind = \"bgm\""), "{index}");
    assert!(!dialogue.contains("voices"), "{dialogue}");
    assert!(out.0.join("resources/wave/bgm01.ogg").is_file() && out.0.join("resources/pic/pic.png").is_file());
    assert!(out.0.join("ir/a01.toml").is_file() && out.0.join("ext/eagls/engine.toml").is_file());
    let vars = std::fs::read_to_string(out.0.join("variables.toml")).unwrap();
    assert!(vars.contains("id = \"_a\"") && vars.contains("id = \"_b\""), "{vars}");
    assert!(task.errors().is_empty(), "{:?}", task.errors());

    // 不写资源：索引照样写全（尺寸），文件不写。
    let out2 = crate::samples::TempDir::new("port-out2");
    let options = PortOptions { resources: false, ..Default::default() };
    export(&g, &out2.0, &options, Codepage::Cp932, &Task::silent()).unwrap();
    let index = read(&out2.0.join("resources/index.toml"));
    let pic = index["resource"].as_array().unwrap().iter().find(|r| r["id"].as_str() == Some("pic/pic")).unwrap().clone();
    assert!(pic["width"].as_integer().is_some_and(|w| w > 0), "{pic:?}");
    assert!(!out2.0.join("resources/pic/pic.png").exists());
}

/// 起始场景、源语言：游戏数据定得了时 --entry / --lang 要一致；定不了时要给。
#[test]
fn entry_and_language() {
    let _ui = crate::UI_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let (_t, g) = game_with("port-entry", &[("a01.dat", b"$s\r\n%")]);
    let run = |entry: Option<&str>, lang: Option<&str>, cp: Codepage| {
        let out = crate::samples::TempDir::new("port-entry-out");
        let options = PortOptions { entry: entry.map(str::to_owned), language: lang.map(str::to_owned), ..Default::default() };
        export(&g, &out.0, &options, cp, &Task::silent()).map(|_| read(&out.0.join("manifest.toml"))).map_err(|e| format!("{e:#}"))
    };
    // 没有启动脚本：要 --entry；给了不在包里的场景也报错。
    assert!(run(None, None, Codepage::Cp932).unwrap_err().contains("--entry"));
    assert_eq!(run(Some("a01"), None, Codepage::Cp932).unwrap()["source"]["entry"].as_str(), Some("a01"));
    assert!(run(Some("zz"), None, Codepage::Cp932).is_err());
    // 编码定的语言：--lang 一致可以，不一致报错；别的编码要 --lang。
    assert!(run(Some("a01"), Some("ja"), Codepage::Cp932).is_ok());
    assert!(run(Some("a01"), Some("en"), Codepage::Cp932).unwrap_err().contains("--lang"));
    assert_eq!(run(Some("a01"), None, Codepage::Gbk).unwrap()["text"]["source_lang"].as_str(), Some("zh-Hans"));
    assert!(run(Some("a01"), None, Codepage::Utf8).unwrap_err().contains("--lang"));
    assert_eq!(run(Some("a01"), Some("en"), Codepage::Utf8).unwrap()["text"]["source_lang"].as_str(), Some("en"));

    let (_t2, g2) = game_with("port-entry2", &[("a01.dat", b"$s\r\n%"), ("iniscriptpri.dat", b"$s\r\n%")]);
    let run2 = |entry: Option<&str>| {
        let out = crate::samples::TempDir::new("port-entry-out2");
        let options = PortOptions { entry: entry.map(str::to_owned), ..Default::default() };
        export(&g2, &out.0, &options, Codepage::Cp932, &Task::silent()).map(|_| read(&out.0.join("manifest.toml"))).map_err(|e| format!("{e:#}"))
    };
    // 引擎找脚本不分大小写；--entry 和它一致可以，不一致报错。
    assert_eq!(run2(None).unwrap()["source"]["entry"].as_str(), Some("iniscriptpri"));
    assert!(run2(Some("IniScriptPri")).is_ok());
    assert!(run2(Some("a01")).unwrap_err().contains("--entry"));
}

/// 样本游戏全部导出：第一个连资源一起导出，其余不导出资源。场景数 = 脚本数，台词数 = 正文语句数，IR 文件数 = 场景数，
/// 全部 TOML 读得回来，0 项失败。统计 native、带 core 的、{native:…} 文字、unresolved。游戏目录只读，输出在临时目录。
#[test]
#[ignore = "需要样本游戏（VNAB_EAGLS_SAMPLES）"]
fn samples_export() {
    let (mut natives, mut cores, mut text_natives, mut unresolved, mut events_all, mut texts_all) = (0usize, 0usize, 0usize, 0usize, 0usize, 0usize);
    let mut by_name: BTreeMap<String, usize> = BTreeMap::new();
    for (k, root) in crate::samples::games().iter().enumerate() {
        let g = Game::open(Some(root.clone()), None, None).unwrap();
        let out = crate::samples::TempDir::new("port-sample");
        let task = Task::silent();
        let options = PortOptions { resources: k == 0, ..Default::default() };
        let summary = export(&g, &out.0, &options, Codepage::Cp932, &task).unwrap_or_else(|e| panic!("{}: {e:#} {:?}", root.display(), task.errors()));
        let sources = scripts(&g, &Task::silent()).unwrap();
        let texts: usize = sources
            .iter()
            .map(|s| {
                s.script
                    .to_ir_with(Codepage::Cp932)
                    .unwrap()
                    .instructions
                    .iter()
                    .filter(|i| i.opcode.operation == vnab_core::ir::Operation::Text(vnab_core::ir::TextOperation::Show))
                    .count()
            })
            .sum();
        let dialogue = read(&out.0.join("dialogue.toml"));
        let lines = dialogue.get("line").and_then(toml::Value::as_array).map_or(0, Vec::len);
        assert_eq!(count(&out.0, "scenes"), sources.len(), "{}", root.display());
        assert_eq!(count(&out.0, "ir"), sources.len(), "{}", root.display());
        assert_eq!(lines, texts, "{}", root.display());
        let files = parse_all(&out.0);
        let index = read(&out.0.join("resources/index.toml"));
        let resources = index.get("resource").and_then(toml::Value::as_array).map_or(0, Vec::len);
        assert!(resources > 1000, "{}: {resources}", root.display());
        for r in index["resource"].as_array().unwrap().iter().filter(|r| r["format"].as_str() == Some("png")) {
            assert!(r["width"].as_integer().is_some_and(|w| w > 0), "{r:?}");
        }
        if options.resources {
            let png = index["resource"].as_array().unwrap().iter().find(|r| r["format"].as_str() == Some("png")).unwrap();
            assert!(out.0.join("resources").join(png["path"].as_str().unwrap()).is_file());
        }
        unresolved += index.get("unresolved").and_then(toml::Value::as_array).map_or(0, Vec::len);
        for f in tomls(&out.0.join("scenes")) {
            for e in read(&f).get("event").and_then(toml::Value::as_array).into_iter().flatten() {
                events_all += 1;
                if e["op"].as_str() == Some("native") {
                    natives += 1;
                    if e.get("core").and_then(toml::Value::as_bool) == Some(true) {
                        cores += 1;
                    } else {
                        *by_name.entry(e["name"].as_str().unwrap_or_default().to_owned()).or_default() += 1;
                    }
                }
            }
        }
        let text = read(&out.0.join("text/ja.toml"));
        for table in ["names", "lines", "choices", "titles"] {
            for v in text.get(table).and_then(toml::Value::as_table).into_iter().flat_map(|t| t.values()) {
                texts_all += 1;
                text_natives += usize::from(v.as_str().unwrap_or_default().contains("{native:"));
            }
        }
        eprintln!("{}：{summary}；{files} 个 TOML；{} 项失败", root.display(), task.errors().len());
        assert!(task.errors().is_empty(), "{}: {:?}", root.display(), task.errors().iter().take(5).collect::<Vec<_>>());
    }
    let mut top: Vec<_> = by_name.into_iter().collect();
    top.sort_by_key(|a| std::cmp::Reverse(a.1));
    eprintln!(
        "事件 {events_all}；native {natives}（带 core {cores}）；文字 {texts_all} 条，带 {{native:…}} 的 {text_natives} 条；unresolved {unresolved}；不带 core 的 native 前几名：{:?}",
        top.iter().take(15).collect::<Vec<_>>()
    );
}
