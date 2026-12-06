//! 架构约束守卫：确保宿主（核心、命令行、界面、公共件）与引擎插件之间保持单向边界。

#![allow(clippy::unwrap_used, clippy::panic)]

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

/// 主体的 crate：不认识任何引擎。
const HOST: [&str; 8] = ["vnab", "vnab-core", "vnab-cli", "vnab-gui", "vnab-studio", "vnab-media", "vnab-media-dll", "vnab-model"];
/// 引擎能用的 crate。
const FOR_ENGINES: [&str; 4] = ["vnab-core", "vnab-kit", "vnab-model", "vnab-media"];
/// 同一段代码（忽略空白）至少这么多字符才算重复。
const DUPLICATE: usize = 400;

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn read(p: &Path) -> String {
    std::fs::read_to_string(p).unwrap_or_else(|e| panic!("{}: {e}", p.display())).replace("\r\n", "\n")
}

fn dirs(p: &Path) -> Vec<String> {
    let list = std::fs::read_dir(p).unwrap().flatten().filter(|e| e.path().join("Cargo.toml").is_file());
    let mut v: Vec<String> = list.map(|e| e.file_name().to_string_lossy().into_owned()).collect();
    v.sort();
    v
}

fn engines() -> Vec<String> {
    dirs(&root().join("engines"))
}

/// 一个 crate 的 Rust 源文件：(从仓库根起的路径, 内容)。
fn sources(krate: &str) -> Vec<(String, String)> {
    fn walk(p: &Path, out: &mut Vec<PathBuf>) {
        for e in std::fs::read_dir(p).into_iter().flatten().flatten() {
            let p = e.path();
            if p.is_dir() {
                walk(&p, out);
            } else if p.extension().is_some_and(|x| x == "rs") {
                out.push(p);
            }
        }
    }
    let base = root().join(krate);
    let mut list = Vec::new();
    walk(&base.join("src"), &mut list);
    list.sort();
    let name = |p: &Path| format!("{krate}/{}", p.strip_prefix(&base).unwrap().to_string_lossy().replace('\\', "/"));
    list.iter().map(|p| (name(p), read(p))).collect()
}

/// 去掉末尾的测试模块。
fn without_tests(t: &str) -> &str {
    t.split("\n#[cfg(test)]\nmod tests").next().unwrap_or(t)
}

/// 去掉注释的一行。
fn code(line: &str) -> &str {
    line.split("//").next().unwrap_or(line)
}

/// `Cargo.toml` 里依赖的本仓库 crate。
fn uses(krate: &str) -> BTreeSet<String> {
    let t = read(&root().join(krate).join("Cargo.toml"));
    let name = format!("vnab-{}", krate.rsplit('/').next().unwrap());
    let own = krate.rsplit('/').next().unwrap();
    let keys = t.lines().filter_map(|l| l.split(['.', ' ', '=']).next()).filter(|k| k.starts_with("vnab-"));
    keys.filter(|k| *k != own && *k != name).map(str::to_owned).collect()
}

/// 引擎私有格式扩展名、特有文件头与旧工具名：宿主代码不能出现这些字面量。
const ENGINE_PRIVATE_LITERALS: [&str; 23] = [
    ".xp3",
    ".ypf",
    ".bsa",
    ".bsg",
    ".hg2",
    ".hg3",
    ".kcs",
    ".cst",
    ".fes",
    ".pimg",
    ".dpak",
    ".anm",
    ".scr",
    ".ybn",
    ".tjs2",
    ".tjs",
    "BSXScript",
    "CSKit",
    "EaglsKit",
    "ParamsKit",
    "YaneKit",
    "#psb",
    "#datapack",
];

#[test]
fn host_knows_no_engine() {
    let ids = engines();
    assert!(ids.len() >= 5, "{ids:?}");
    let mut bad = Vec::new();
    for krate in HOST {
        for (file, text) in sources(&format!("crates/{krate}")) {
            if file.ends_with("/tests.rs") {
                continue;
            }
            for (n, line) in without_tests(&text).lines().enumerate() {
                let line = code(line);
                let named = ids
                    .iter()
                    .any(|id| line.contains(&format!("\"{id}\"")) || line.contains(&format!("vnab_{id}::")) || line.contains(&format!("engines/{id}")));
                let private_lit = literals(line).into_iter().any(|s| ENGINE_PRIVATE_LITERALS.iter().any(|p| s.contains(p)));
                // 按引擎分支（`engine.id() == …`）或宿主硬编码引擎私有扩展名 / 格式头。
                if named || private_lit || line.contains(".id() == \"") || line.contains("match engine.id()") {
                    bad.push(format!("{file}:{}: {}", n + 1, line.trim()));
                }
            }
        }
    }
    assert!(bad.is_empty(), "主体里不能有引擎专有的代码，放进引擎插件，或者给接口加一个通用的方法：\n{}", bad.join("\n"));
}

#[test]
fn dependencies_point_one_way() {
    for krate in HOST {
        let bad: Vec<String> = uses(&format!("crates/{krate}")).into_iter().filter(|d| !HOST.contains(&d.as_str())).collect();
        assert!(bad.is_empty(), "{krate} 不能依赖 {bad:?}");
    }
    assert_eq!(uses("crates/vnab-kit"), BTreeSet::from(["vnab-core".to_owned()]), "vnab-kit 只依赖核心");
    for id in engines() {
        let bad: Vec<String> = uses(&format!("engines/{id}")).into_iter().filter(|d| !FOR_ENGINES.contains(&d.as_str())).collect();
        assert!(bad.is_empty(), "引擎 {id} 不能依赖 {bad:?}（引擎之间不能互相依赖，公共的放进 vnab-kit）");
    }
}

#[test]
fn every_engine_is_complete() {
    let workspace = read(&root().join("Cargo.toml"));
    let has_docs = root().join("docs").is_dir();
    if !has_docs {
        eprintln!("仓库不含文档目录，跳过引擎文档文件检查");
    }
    for id in engines() {
        let all: String = sources(&format!("engines/{id}")).into_iter().map(|x| x.1).collect();
        assert!(workspace.contains(&format!("\"engines/{id}\"")), "{id}: Cargo.toml 的 members 里没有");
        if has_docs {
            assert!(root().join("docs").join("engines").join(format!("{id}.md")).is_file(), "{id}: 缺少引擎文档文件");
        }
        for (what, why) in [
            ("register_engine!", "没有登记"),
            ("plugin::verify::", "没有插件接口的逐项核对"),
            ("vnab_kit::cli::check(", "没有命令行的检查"),
            ("fn export_port(", "没有移植数据包"),
        ] {
            assert!(all.contains(what), "{id}: {why}（{what}）");
        }
        // 帮助、报错、语言由 vnab-kit 做，引擎不自己来。
        for own in ["help_template(", "clap::error::", "render_help("] {
            assert!(!all.contains(own), "{id}: 命令行的骨架用 vnab_kit::cli（{own}）");
        }
    }
}

/// 一行代码里的字符串字面量（`"…"`、`r"…"`，粗略：认 `\"` 转义）。
fn literals(line: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur: Option<String> = None;
    let mut chars = line.chars().peekable();
    let mut raw = false;
    while let Some(c) = chars.next() {
        match &mut cur {
            None if c == '"' => {
                raw = false;
                cur = Some(String::new());
            }
            None if c == 'r' && chars.peek() == Some(&'"') => {
                chars.next();
                raw = true;
                cur = Some(String::new());
            }
            None => {}
            Some(s) if c == '\\' && !raw => {
                if let Some(n) = chars.next() {
                    s.push('\\');
                    s.push(n);
                }
            }
            Some(s) if c == '"' => {
                out.push(std::mem::take(s));
                cur = None;
            }
            Some(s) => s.push(c),
        }
    }
    out
}

/// 旧的工作目录名：一律不再读写（不兼容、不迁移）。
const OLD_WORK_DIRS: [&str; 11] =
    ["archive_unpack", "archive_out", "scr_txt", "scr_src", "scr_out", "msg_txt", "pic_layers", "save_out", "save_txt", "cfg_out", "viewer_orig"];
/// 工作目录里的目录名、文件名：只能经 `vnab_core::workplace` 取，不能自己 `work.join("…")`。
const WORK_NAMES: [&str; 30] = [
    "archive",
    "unpack",
    "out",
    "scr",
    "txt",
    "wk",
    "src",
    "msg",
    "data",
    "cfg",
    "pic",
    "png",
    "fix",
    "fix_pre",
    "fix_do",
    "fix_finish",
    "new",
    "layers",
    "gallery",
    "character",
    "save",
    "model",
    "flow",
    "port",
    "analysis",
    "exe.toml",
    "natives.toml",
    "names.txt",
    "orig",
    "workplace",
];

#[test]
fn workplace_paths_come_from_one_place() {
    let mut crates: Vec<String> = engines().into_iter().map(|id| format!("engines/{id}")).collect();
    crates.extend(["crates/vnab", "crates/vnab-cli", "crates/vnab-gui", "crates/vnab-kit", "crates/vnab-core"].map(str::to_owned));
    let mut bad = Vec::new();
    for krate in &crates {
        let mut files = sources(krate);
        // 引擎的样本测试也算。
        let tests = root().join(krate).join("test");
        for e in std::fs::read_dir(&tests).into_iter().flatten().flatten() {
            if e.path().extension().is_some_and(|x| x == "rs") {
                files.push((format!("{krate}/test/{}", e.file_name().to_string_lossy()), read(&e.path())));
            }
        }
        for (file, text) in files {
            // 定义这些名字的地方。
            if file == "crates/vnab-core/src/workplace.rs" || file.ends_with("/fsx.rs") {
                continue;
            }
            for (n, line) in text.lines().enumerate() {
                let line = code(line);
                let old = literals(line).into_iter().find(|s| OLD_WORK_DIRS.iter().any(|o| s.contains(o)));
                // `work.join("pic")`、`game.work("msg")`、`work().join("port")`……
                let joined = WORK_NAMES.iter().find(|w| {
                    let lit = format!("(\"{w}\")");
                    line.match_indices(&lit).any(|(at, _)| {
                        let before = &line[..at];
                        let call = before.ends_with(".join") || before.ends_with("work");
                        let recv = before.trim_end_matches(".join").rsplit([' ', '&', ',', '{', '=', '|']).next().unwrap_or_default();
                        call && recv.contains("work")
                    })
                });
                if old.is_some() || joined.is_some() {
                    bad.push(format!("{file}:{}: {}", n + 1, line.trim()));
                }
            }
        }
    }
    assert!(bad.is_empty(), "工作目录的路径只能经 vnab_core::workplace 取，旧目录名不再用：\n{}", bad.join("\n"));
}

/// 一个文件里的函数：(名字, 去掉空白的内容)。
fn functions(text: &str) -> Vec<(String, String)> {
    let lines: Vec<&str> = without_tests(text).lines().collect();
    let mut out = Vec::new();
    for (n, line) in lines.iter().enumerate() {
        let indent = line.len() - line.trim_start().len();
        let head =
            line.trim_start().trim_start_matches("pub ").trim_start_matches("pub(crate) ").trim_start_matches("pub(super) ").trim_start_matches("const ");
        let Some(rest) = head.strip_prefix("fn ") else { continue };
        let close = format!("{}}}", " ".repeat(indent));
        let Some(end) = lines.iter().skip(n + 1).position(|l| *l == close) else { continue };
        let name = rest.split(['(', '<']).next().unwrap_or_default().to_owned();
        let body: String = lines.get(n + 1..n + 1 + end).unwrap_or_default().iter().flat_map(|l| code(l).chars()).filter(|c| !c.is_whitespace()).collect();
        out.push((name, body));
    }
    out
}

#[test]
fn cache_scopes_belong_to_their_owner() {
    let mut bad = Vec::new();
    for krate in HOST {
        for (file, text) in sources(&format!("crates/{krate}")) {
            if file.ends_with("/tests.rs") {
                continue;
            }
            if file == "crates/vnab-core/src/cache.rs" {
                continue;
            }
            for (n, line) in without_tests(&text).lines().enumerate() {
                let c = code(line);
                if c.contains("Scope::engine(") || c.contains("Scope::Engine") {
                    bad.push(format!("{file}:{}: 宿主代码不能使用引擎缓存作用域（应使用 Scope::host）", n + 1));
                }
            }
        }
    }
    for id in engines() {
        for (file, text) in sources(&format!("engines/{id}")) {
            for (n, line) in without_tests(&text).lines().enumerate() {
                let c = code(line);
                if c.contains("Scope::host(") || c.contains("Scope::Host") {
                    bad.push(format!("{file}:{}: 引擎 {id} 不能使用宿主缓存作用域（应使用 Scope::engine(\"{id}\", …)）", n + 1));
                }
                if let Some(pos) = c.find("Scope::engine(") {
                    let rest = &c[pos + "Scope::engine(".len()..];
                    let expected = format!("\"{id}\"");
                    if !rest.trim_start().starts_with(&expected) {
                        bad.push(format!("{file}:{}: 引擎 {id} 的 Scope::engine 首参必须是 {expected}，实际：{}", n + 1, c.trim()));
                    }
                }
            }
        }
    }
    assert!(bad.is_empty(), "缓存作用域必须严格归属于宿主或对应引擎：\n{}", bad.join("\n"));
}

#[test]
fn engines_do_not_copy_each_other() {
    let mut seen: BTreeMap<(String, String), BTreeSet<String>> = BTreeMap::new();
    for id in engines() {
        for (_, text) in sources(&format!("engines/{id}")) {
            for f in functions(&text).into_iter().filter(|f| f.1.len() >= DUPLICATE) {
                seen.entry(f).or_default().insert(id.clone());
            }
        }
    }
    let bad: Vec<String> = seen.into_iter().filter(|x| x.1.len() > 1).map(|((name, body), who)| format!("{name}（{} 字符）：{who:?}", body.len())).collect();
    assert!(bad.is_empty(), "几个引擎里有一模一样的函数，放进 vnab-kit：\n{}", bad.join("\n"));
}
