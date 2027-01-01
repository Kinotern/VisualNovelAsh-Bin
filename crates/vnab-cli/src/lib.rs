//! vnab 命令行入口：分发引擎插件命令、向终端输出进度与日志、支持 Ctrl+C 取消，
//! 并基于各插件菜单项提供交互式菜单。
//!
//! ```text
//! vnab                              启动交互式菜单
//! vnab <engine> [-g DIR] <cmd...>   运行指定引擎命令（如 `vnab params -g D:\game pak extract`）
//! vnab -g DIR <cmd...>              识别 DIR 所属引擎并运行对应命令
//! vnab port -g GAME [-o OUT]        导出移植数据包（vnab-port v2）
//! vnab identify DIR                 显示 DIR 所属引擎及识别依据
//! vnab plugins                      列出引擎插件（含加载失败项）
//! vnab support                      打印格式支持表
//! ```

#[macro_use]
extern crate vnab_core;

mod archive;
mod menu;
pub mod pe;
pub mod search;
pub mod support;
pub mod term;
pub mod unpack;

pub use menu::split_args;

use std::path::PathBuf;
use std::sync::{Mutex, PoisonError};

use anyhow::Context as _;
use console::style;
use vnab_core::Task;
use vnab_core::engine::{self, Engine};
use vnab_core::log::{Cat, Group, Line, Record, Table};
use vnab_core::task::Sink as _;

/// 当前可被 Ctrl+C 取消的任务句柄。
static CURRENT: Mutex<Option<Task>> = Mutex::new(None);

fn install_ctrl_c() {
    let _ = ctrlc::set_handler(|| {
        let cur = CURRENT.lock().unwrap_or_else(PoisonError::into_inner).clone();
        match cur {
            Some(t) if !t.is_cancelled() => {
                eprintln!("\n{}", style(tr!("正在停止……", "Stopping...")).yellow());
                t.cancel();
            }
            _ => std::process::exit(130),
        }
    });
}

/// 在 Ctrl+C 取消句柄保护下执行终端任务，自动清理 `CURRENT` 并处理取消状态。
pub(crate) fn with_current(task: &Task, f: impl FnOnce() -> anyhow::Result<()>) -> anyhow::Result<bool> {
    *CURRENT.lock().unwrap_or_else(PoisonError::into_inner) = Some(task.clone());
    let r = f();
    *CURRENT.lock().unwrap_or_else(PoisonError::into_inner) = None;
    match r {
        Ok(()) => Ok(true),
        Err(err) if vnab_core::task::is_cancelled(&err) => {
            task.put(Line::warn(Cat::Task, tr!("已停止", "Stopped")).value(vnab_core::log::secs(task.secs())));
            Ok(false)
        }
        Err(err) => Err(err),
    }
}

/// 在终端中运行单条引擎命令；若被取消则返回 `Ok(false)`。
pub fn run_engine(e: &'static dyn Engine, args: &[String]) -> anyhow::Result<bool> {
    let task = Task::new(term::Terminal::default());
    with_current(&task, || e.run(args, &task).and_then(|()| task.summary()))
}

/// 从参数中解析 `-g DIR` / `--game DIR` / `-g=DIR` / `--game=DIR`；缺少目录值时报错。
fn game_arg(args: &[String]) -> anyhow::Result<Option<PathBuf>> {
    for (i, a) in args.iter().enumerate() {
        if a == "-g" || a == "--game" {
            let dir = args.get(i + 1).filter(|v| !v.starts_with('-'));
            let dir = dir.with_context(|| trf!("{a} 缺少游戏目录", "{a} needs a game directory"))?;
            return Ok(Some(PathBuf::from(dir)));
        }
        if let Some(rest) = a.strip_prefix("-g=").or_else(|| a.strip_prefix("--game=")) {
            let flag = if a.starts_with("-g=") { "-g" } else { "--game" };
            anyhow::ensure!(!rest.is_empty(), "{}", trf!("{flag} 缺少游戏目录", "{flag} needs a game directory"));
            return Ok(Some(PathBuf::from(rest)));
        }
    }
    Ok(None)
}

/// `vnab port` 解析结果：游戏目录、输出目录与导出选项。
#[derive(Debug)]
struct PortArgs {
    game: PathBuf,
    out: Option<PathBuf>,
    options: vnab_core::port::PortOptions,
}

fn port_usage() -> &'static str {
    tr!(
        "用法：vnab port -g <游戏目录> [-o <输出目录>] [--no-ir] [--no-resources] [--entry <起始场景>] [--lang <源语言>]",
        "Usage: vnab port -g <game> [-o <out>] [--no-ir] [--no-resources] [--entry <scene>] [--lang <language>]"
    )
}

/// 校验并解析 `vnab port` 参数：仅接受已知选项且不可重复，所需目录均需有效。
fn port_args(args: &[String]) -> anyhow::Result<PortArgs> {
    let (mut game, mut out) = (None, None);
    let mut options = vnab_core::port::PortOptions::default();
    let mut seen: Vec<&str> = Vec::new();
    let mut it = args.iter();
    while let Some(a) = it.next() {
        let name = match a.as_str() {
            "-g" | "--game" => "--game",
            "-o" | "--out" => "--out",
            "--no-ir" | "--no-resources" | "--entry" | "--lang" => a.as_str(),
            _ => anyhow::bail!("{}\n{}", trf!("vnab port 未知参数：{a}", "vnab port: unknown argument {a}"), port_usage()),
        };
        anyhow::ensure!(!seen.contains(&name), "{}", trf!("参数 {a} 重复指定", "argument {a} is given twice"));
        seen.push(name);
        match name {
            "--game" | "--out" => {
                let v = it.next().filter(|v| !v.starts_with('-'));
                let v = PathBuf::from(v.with_context(|| trf!("{a} 缺少目录路径", "{a} needs a directory"))?);
                if name == "--game" { game = Some(v) } else { out = Some(v) }
            }
            "--entry" | "--lang" => {
                let v = it.next().filter(|v| !v.starts_with('-') && !v.is_empty()).with_context(|| trf!("{a} 缺少参数值", "{a} needs a value"))?;
                if name == "--entry" { options.entry = Some(v.clone()) } else { options.language = Some(v.clone()) }
            }
            "--no-ir" => options.ir = false,
            _ => options.resources = false,
        }
    }
    let game = game.with_context(|| port_usage().to_owned())?;
    Ok(PortArgs { game, out, options })
}

/// 按任务日志格式向 stderr 输出一条记录。
fn say(r: impl Into<Record>) {
    term::Terminal::default().record(&r.into());
}

fn print_error(e: &anyhow::Error) {
    let causes: Vec<String> = e.chain().skip(1).map(|c| trf!("原因：{c}", "Cause: {c}")).collect();
    let head = Line::error(Cat::Command, e.to_string());
    if causes.is_empty() { say(head) } else { say(Group::new(head).open().all().list(&causes)) }
}

/// 顶层帮助文本：基本用法与已加载引擎列表。
#[must_use]
pub fn help() -> String {
    let mut s = String::new();
    s.push_str(tr!(
        "vnab —— 视觉小说引擎资源工具\n\n用法：\n  vnab-cli                          交互菜单\n  vnab-cli gui [目录]               资源浏览器\n  vnab-cli gui --viewer <游戏目录>  立绘查看器\n  vnab-cli <引擎> [-g 游戏目录] <命令…>  运行引擎命令（<引擎> -h 看命令）\n  vnab-cli -g <游戏目录> <命令…>     自动识别引擎后运行\n  vnab-cli search -g <目录> [词] [选项]  全局搜索（支持内容与对象双正则）\n  vnab-cli pe <文件>                静态检测 PE 基础信息、节表熵值与加壳情况\n  vnab-cli unpack <exe> [-o 输出]   静态识别并解开 exe 壳（不覆盖原文件）\n  vnab-cli port -g <游戏目录> [-o 输出]  导出移植数据包（vnab-port v2）\n  vnab-cli identify <目录>          识别引擎\n  vnab-cli plugins                  列出引擎插件\n  vnab-cli support                  输出格式支持表\n",
        "vnab — visual novel engine resource tool\n\nUsage:\n  vnab-cli                          interactive menu\n  vnab-cli gui [DIR]                resource browser\n  vnab-cli gui --viewer GAME        character viewer\n  vnab-cli <engine> [-g GAME] <cmd...>  run an engine command (<engine> -h lists commands)\n  vnab-cli -g GAME <cmd...>          identify the engine, then run\n  vnab-cli search -g DIR [QUERY] [OPTS]  global search (query regex + target regex)\n  vnab-cli pe FILE                  statically inspect PE headers, sections, entropy & packers\n  vnab-cli unpack EXE [-o OUT]      statically unpack an exe (never overwrites)\n  vnab-cli port -g GAME [-o OUT]    export the port package (vnab-port v2)\n  vnab-cli identify DIR             identify the engine\n  vnab-cli plugins                  list the engine plugins\n  vnab-cli support                  print the format support table\n"
    ));
    s.push_str(tr!(
        "  archive list <文件> / archive extract <文件> -o <新目录>  通用压缩包\n  stego list <视频> / stego extract <视频> -o <新目录> [--unpack]  内嵌文件\n  stego inspect <视频> <内嵌归档> [内层归档 …]  浏览内层清单\n\n引擎：\n",
        "  archive list FILE / archive extract FILE -o NEW_DIR  generic archives\n  stego list VIDEO / stego extract VIDEO -o NEW_DIR [--unpack]  embedded files\n  stego inspect VIDEO PAYLOAD [NESTED …]  browse embedded archives\n\nEngines:\n"
    ));
    for e in engine::engines() {
        s.push_str(&format!("  {:<8} {} — {}\n", e.id(), e.name(), e.description()));
    }
    if engine::engines().is_empty() {
        s.push_str(&format!("  {}\n", no_plugins()));
    }
    s
}

/// 未发现任何引擎插件时的提示文本。
fn no_plugins() -> String {
    trf!(
        "没有引擎插件：把 vnab_*.dll 放到 {}",
        "no engine plugins: put vnab_*.dll into {}",
        vnab_core::plugin::folder().map_or_else(|e| format!("{e:#}"), |p| p.display().to_string())
    )
}

/// 执行 `vnab plugins`，列出可用与加载失败的引擎插件。
fn plugins() {
    let list = vnab_core::plugin::plugins();
    let mut t = Table::new(&[tr!("引擎", "Engine"), tr!("名字", "Name"), tr!("版本", "Version"), tr!("文件", "File")]);
    for p in &list {
        t.row([p.engine.id().to_owned(), p.engine.name().to_owned(), p.version.clone(), p.path.display().to_string()]);
    }
    let head = Line::info(Cat::Plugin, vnab_core::log::items(list.len(), "个引擎插件", "engine plugins"));
    say(Group::new(head).open().all().with(t));
    for p in vnab_core::plugin::problems() {
        say(Line::error(Cat::Plugin, trf!("未加载：{}", "Not loaded: {}", p.error)).value(p.path.display().to_string()));
    }
    if engine::engines().is_empty() {
        say(Line::warn(Cat::Plugin, no_plugins()));
    }
}

/// 命令行模式主入口，返回进程退出码。
#[must_use]
pub fn main(args: &[String]) -> i32 {
    if let Err(e) = vnab_core::run_log::init() {
        eprintln!("{}", trf!("无法在程序目录创建运行日志：{e}", "Cannot create a run log beside the executable: {e}"));
    }
    install_ctrl_c();
    // 列表、菜单等无法直接返回错误的插件调用会立即在此打印报错，后续任务调用同样会报错。
    vnab_core::plugin::on_failure(|title, error| {
        say(Line::error(Cat::Plugin, error.to_owned()).value(title.to_owned()));
    });
    let code = match dispatch(args) {
        Ok(true) => 0,
        Ok(false) => 130,
        Err(e) => {
            vnab_core::run_log::message(format!("命令行错误：{e:#}"));
            print_error(&e);
            1
        }
    };
    vnab_core::run_log::finish();
    code
}

/// 校验子命令不含多余位置参数（恰好接受 `n` 个参数）。
fn no_more(args: &[String], n: usize) -> anyhow::Result<()> {
    match args.get(n + 1) {
        Some(extra) => {
            anyhow::bail!("{}", trf!("{} 未知参数：{extra}（运行 vnab-cli -h 查看用法）", "{}: unknown argument {extra} (see vnab-cli -h)", args[0]))
        }
        None => Ok(()),
    }
}

fn dispatch(args: &[String]) -> anyhow::Result<bool> {
    let Some(first) = args.first() else {
        menu::run()?;
        return Ok(true);
    };
    match first.as_str() {
        "-h" | "--help" | "help" => {
            no_more(args, 0)?;
            eprint!("{}", help());
            Ok(true)
        }
        "support" => {
            no_more(args, 0)?;
            print!("{}", support::markdown());
            Ok(true)
        }
        "plugins" => {
            no_more(args, 0)?;
            plugins();
            Ok(true)
        }
        "port" => port(args.get(1..).unwrap_or_default()),
        "pe" => pe::run(args.get(1..).unwrap_or_default()),
        "unpack" => unpack::run(args.get(1..).unwrap_or_default()),
        "archive" | "stego" => archive::run(first, args.get(1..).unwrap_or_default()),
        "search" => search::run(args.get(1..).unwrap_or_default()),
        "identify" => {
            no_more(args, 1)?;
            let dir = args.get(1).map(PathBuf::from).with_context(|| tr!("用法：vnab identify <目录>", "Usage: vnab identify <dir>"))?;
            match engine::identify_folder(&dir, &Task::silent())? {
                engine::Folder::Game(id) => say(id.record()),
                engine::Folder::Games(games) => say(engine::Identified::games(&dir, &games)),
                engine::Folder::Unknown => say(engine::Identified::none(&dir)),
            }
            Ok(true)
        }
        id if let Some(e) = engine::by_id(id) => run_engine(e, args.get(1..).unwrap_or_default()),
        _ => {
            let Some(dir) = game_arg(args)? else {
                anyhow::bail!("{}", trf!("未知命令 {first}（运行 vnab-cli -h 查看用法）", "Unknown command {first} (see vnab-cli -h)"));
            };
            let Some(id) = engine::identify(&dir, &Task::silent())? else {
                anyhow::bail!("{}", trf!("{} 不是已知的游戏目录", "{} is not a recognised game directory", dir.display()));
            };
            run_engine(id.engine, args)
        }
    }
}

/// `vnab port -g GAME [-o OUT] [--no-ir] [--no-resources]`：导出移植数据包（`vnab-port` v2）。
fn port(args: &[String]) -> anyhow::Result<bool> {
    let a = port_args(args)?;
    let task = Task::new(term::Terminal::default());
    with_current(&task, || {
        let Some(id) = engine::identify(&a.game, &task)? else {
            anyhow::bail!("{}", trf!("{} 不是已知的游戏目录", "{} is not a recognised game directory", a.game.display()));
        };
        // 复用资源浏览器同一套设置（配置文件损坏直接报错，不视作“无设置”）。
        let es = vnab_core::browse::engine_settings(&vnab_core::browse::browser_settings()?, id.engine.id())?;
        let game = id.engine.open_task(&id.root, &task)?;
        vnab_core::fsx::protect(&id.root);
        let work = game.work().to_path_buf();
        let out = a.out.unwrap_or_else(|| vnab_core::workplace::PORT.under(&work));
        let summary = game.export_port(&out, &a.options, &es, &task)?;
        task.summary()?;
        task.total(Line::ok(Cat::Port, summary).to(&out, &[&work, &id.root]));
        Ok(())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn a(s: &str) -> Vec<String> {
        s.split(' ').filter(|x| !x.is_empty()).map(str::to_owned).collect()
    }

    #[test]
    fn port_arguments_are_strict() {
        let p = port_args(&a("-g G --no-ir -o O")).unwrap();
        assert_eq!((p.game, p.out, p.options.ir, p.options.resources), (PathBuf::from("G"), Some(PathBuf::from("O")), false, true));
        assert!(port_args(&a("--game G --no-resources")).unwrap().out.is_none());
        for bad in ["", "-o O", "-g", "-g G -o", "-g G -o --no-ir", "-g G --no-resource", "-g G -g H", "-g G --no-ir --no-ir", "G"] {
            assert!(port_args(&a(bad)).is_err(), "{bad}");
        }
        assert_eq!(game_arg(&a("x -g D y")).unwrap(), Some(PathBuf::from("D")));
        assert_eq!(game_arg(&a("x -g=D y")).unwrap(), Some(PathBuf::from("D")));
        assert_eq!(game_arg(&a("x --game=D y")).unwrap(), Some(PathBuf::from("D")));
        assert!(game_arg(&a("x -g=")).is_err() && game_arg(&a("x --game=")).is_err());
        assert!(game_arg(&a("x -g")).is_err() && game_arg(&a("x -g -w")).is_err() && game_arg(&a("x")).unwrap().is_none());
        assert!(no_more(&a("support x"), 0).is_err() && no_more(&a("identify D"), 1).is_ok());
    }
}
