//! 交互式菜单：选择游戏目录（自动识别所属引擎），再按编号挑选引擎插件提供的菜单项。
//! 编号后可直接附加参数（如 `3 --encoding gbk`），输入 `3 -h` 查看该命令帮助，也可直接输入完整命令行。

use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};

use console::style;
use vnab_core::Task;
use vnab_core::engine::{self, Ask, Identified, MenuEntry};

fn read_line(prompt: &str) -> Option<String> {
    eprint!("{}", style(prompt).bold());
    let _ = std::io::stderr().flush();
    let mut line = String::new();
    match std::io::stdin().lock().read_line(&mut line) {
        Ok(0) => None,
        Err(e) => {
            eprintln!("{}", style(trf!("无法读取输入：{e}", "cannot read the input: {e}")).red());
            None
        }
        Ok(_) => Some(line.trim().to_owned()),
    }
}

/// 按空白拆分命令行；双引号内的空白视为同一参数（Windows 路径常含空格）。
#[must_use]
pub fn split_args(line: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let (mut quoted, mut any) = (false, false);
    for c in line.chars() {
        match c {
            '"' => {
                quoted = !quoted;
                any = true;
            }
            c if c.is_whitespace() && !quoted => {
                if any || !cur.is_empty() {
                    out.push(std::mem::take(&mut cur));
                }
                any = false;
            }
            c => cur.push(c),
        }
    }
    if any || !cur.is_empty() {
        out.push(cur);
    }
    out
}

/// 从 `input` 解析所选下标：支持 1 基序号或名称/值，以逗号或空格分隔。若任一项无法匹配，
/// 或同时撞上某项序号与另一项名称，则整句拒绝（避免按半懂的输入误执行）。
fn parse_picks(input: &str, choices: &[(String, String)]) -> Result<Vec<usize>, String> {
    let mut picked = Vec::new();
    let mut unknown = Vec::new();
    for part in input.split([',', '，', ' ']).map(str::trim).filter(|p| !p.is_empty()) {
        let by_number = part.parse::<usize>().ok().and_then(|n| n.checked_sub(1)).filter(|&i| i < choices.len());
        let p = part.to_lowercase();
        let by_name = choices.iter().position(|(v, l)| v.to_lowercase() == p || l.to_lowercase() == p);
        let found = match (by_number, by_name) {
            (Some(a), Some(b)) if a != b => {
                return Err(trf!(
                    "“{part}”既是第 {} 项的编号，又是第 {} 项的名字",
                    "\"{part}\" is the number of item {} and the name of item {}",
                    a + 1,
                    b + 1
                ));
            }
            (a, b) => a.or(b),
        };
        match found {
            Some(i) if !picked.contains(&i) => picked.push(i),
            Some(_) => {}
            None => unknown.push(part.to_owned()),
        }
    }
    if unknown.is_empty() { Ok(picked) } else { Err(trf!("没有这些项：{}", "no such items: {}", unknown.join(", "))) }
}

/// 询问 `y` / `n`（直接回车取默认值）；其余输入将重新询问。
fn yes_no(prompt: &str, default: bool) -> Option<bool> {
    let hint = match (vnab_core::i18n::zh(), default) {
        (true, true) => "（Y/n，回车 = 是）",
        (true, false) => "（y/N，回车 = 否）",
        (false, true) => " (Y/n, Enter = yes)",
        (false, false) => " (y/N, Enter = no)",
    };
    loop {
        let a = read_line(&format!("{prompt}{hint}"))?;
        match a.to_lowercase().as_str() {
            "" => return Some(default),
            "y" | "yes" | "是" => return Some(true),
            "n" | "no" | "否" => return Some(false),
            _ => eprintln!("{}", style(tr!("请回答 y 或 n", "Please answer y or n")).yellow()),
        }
    }
}

/// 依次询问菜单项的交互问题，并将回答转为附加命令行参数；返回 `None` 表示用户放弃。
fn answer(game: &dyn vnab_core::engine::Game, work: Option<&Path>, asks: &[Ask]) -> anyhow::Result<Option<Vec<String>>> {
    let mut out = Vec::new();
    let mut took_all = false;
    for a in asks {
        match a {
            Ask::Pick { prompt, source, multi, flag } => {
                let choices = game.menu_choices(source, &work.map_or_else(|| game.work(), Path::to_path_buf))?;
                if choices.is_empty() {
                    eprintln!("{}", style(trf!("没有可选的{prompt}", "No {prompt} to choose from")).yellow());
                    return Ok(None);
                }
                for (i, (_, label)) in choices.iter().enumerate() {
                    eprintln!("  {:>2}. {label}", i + 1);
                }
                let q = if *multi {
                    trf!(
                        "要处理的{prompt}（回车 = 全部；或输入编号 / 名字，逗号分隔）：",
                        "Which {prompt} (Enter = all; or numbers / names, comma-separated): "
                    )
                } else {
                    trf!("选一个{prompt}（编号或名字）：", "Pick one {prompt} (number or name): ")
                };
                let Some(input) = read_line(&q) else { return Ok(None) };
                if input.is_empty() && *multi {
                    took_all = true;
                    continue;
                }
                let picked = match parse_picks(&input, &choices) {
                    Ok(p) => p,
                    Err(e) => {
                        eprintln!("{}", style(e).yellow());
                        return Ok(None);
                    }
                };
                if picked.is_empty() || (!multi && picked.len() != 1) {
                    eprintln!("{}", style(tr!("要选一项", "Pick one item")).yellow());
                    return Ok(None);
                }
                took_all = *multi && picked.len() == choices.len();
                for i in picked {
                    if let Some((value, _)) = choices.get(i) {
                        out.extend(flag.iter().cloned());
                        out.push(value.clone());
                    }
                }
            }
            Ask::YesNo { prompt, default, if_yes, if_no, only_when_all, when_any } => {
                if *only_when_all && !took_all {
                    continue;
                }
                if let Some(src) = when_any
                    && game.menu_choices(src, &work.map_or_else(|| game.work(), Path::to_path_buf))?.is_empty()
                {
                    continue;
                }
                let Some(y) = yes_no(prompt, *default) else { return Ok(None) };
                out.extend(if y { if_yes } else { if_no }.iter().cloned());
            }
        }
    }
    Ok(Some(out))
}

struct Session {
    game: Identified,
    work: Option<PathBuf>,
    opened: Option<std::sync::Arc<dyn vnab_core::engine::Game>>,
}

impl Session {
    fn new(game: Identified, work: Option<PathBuf>) -> Self {
        Self { game, work, opened: None }
    }

    fn open_game(&mut self) -> anyhow::Result<std::sync::Arc<dyn vnab_core::engine::Game>> {
        if let Some(g) = &self.opened {
            return Ok(std::sync::Arc::clone(g));
        }
        let g = self.game.engine.open(&self.game.root)?;
        self.opened = Some(std::sync::Arc::clone(&g));
        Ok(g)
    }
}

enum Open {
    Opened(Session),
    Retry,
    Eof,
}

fn choose_game() -> anyhow::Result<Option<Session>> {
    loop {
        // 若当前目录本身是游戏目录则直接作为默认候选；检查失败原因会如实提示，不误判为“非游戏目录”。
        let here = match std::env::current_dir() {
            Ok(dir) => match engine::identify(&dir, &Task::silent()) {
                Ok(found) => found,
                Err(e) => {
                    eprintln!("{}", style(format!("{e:#}")).red());
                    None
                }
            },
            Err(e) => {
                eprintln!("{}", style(trf!("无法获取当前目录：{e}", "cannot get the current folder: {e}")).red());
                None
            }
        };
        if let Some(game) = here {
            let ans = read_line(&trf!(
                "当前目录是 {} 游戏，用它吗？（回车 = 是，或输入别的游戏目录）：",
                "The current folder is a {} game. Use it? (Enter = yes, or type another game folder): ",
                game.engine.name()
            ));
            match ans {
                None => return Ok(None),
                Some(a) if a.is_empty() => return Ok(Some(Session::new(game, None))),
                Some(a) => match open(&a)? {
                    Open::Opened(s) => return Ok(Some(s)),
                    Open::Eof => return Ok(None),
                    Open::Retry => continue,
                },
            }
        }
        let Some(a) = read_line(tr!("游戏目录（空行退出）：", "Game folder (empty line quits): ")) else { return Ok(None) };
        if a.is_empty() {
            return Ok(None);
        }
        match open(&a)? {
            Open::Opened(s) => return Ok(Some(s)),
            Open::Eof => return Ok(None),
            Open::Retry => {}
        }
    }
}

fn open(input: &str) -> anyhow::Result<Open> {
    let dir = PathBuf::from(input.trim_matches('"'));
    match engine::identify(&dir, &Task::silent()) {
        Ok(Some(game)) => {
            // 此处输入结束（EOF）表示退出，而非采用默认工作目录。
            let Some(w) = read_line(tr!("工作目录（回车 = <游戏>\\workplace）：", "Work folder (Enter = <game>\\workplace): ")) else {
                return Ok(Open::Eof);
            };
            let work = (!w.is_empty()).then(|| PathBuf::from(w.trim_matches('"')));
            Ok(Open::Opened(Session::new(game, work)))
        }
        Ok(None) => {
            eprintln!("{}", style(trf!("{} 不是已知的游戏目录", "{} is not a recognised game folder", dir.display())).yellow());
            Ok(Open::Retry)
        }
        Err(e) => {
            eprintln!("{}", style(format!("{e:#}")).red());
            Ok(Open::Retry)
        }
    }
}

fn rule_width() -> usize {
    let t = console::Term::stderr();
    if t.is_term() { usize::from(t.size().1).clamp(40, 100) } else { 60 }
}

fn show(s: &Session, items: &[MenuEntry]) {
    let line = "─".repeat(rule_width());
    let (l_eng, l_dir, l_work) = (tr!("引擎", "Engine"), tr!("目录", "Dir"), tr!("工作", "Work"));
    let lw = [l_eng, l_dir, l_work].into_iter().map(vnab_core::text::width).max().unwrap_or(4);
    eprintln!("\n{}", style(&line).dim());
    eprintln!(" {}  {} ({})", style(vnab_core::text::pad(l_eng, lw)).dim(), style(s.game.engine.name()).bold(), s.game.engine.id());
    eprintln!(" {}  {}", style(vnab_core::text::pad(l_dir, lw)).dim(), s.game.root.display());
    let work = s.work.clone().unwrap_or_else(|| vnab_core::workplace::default_for(&s.game.root));
    eprintln!(" {}  {}", style(vnab_core::text::pad(l_work, lw)).dim(), work.display());
    eprintln!("{}", style(&line).dim());
    let width = items.iter().map(|i| vnab_core::text::width(&i.title)).max().unwrap_or(0);
    let mut group = "";
    for (n, it) in items.iter().enumerate() {
        if it.group != group {
            group = &it.group;
            eprintln!(" {}", style(group).yellow().bold());
        }
        eprintln!("   {} {} {}", style(format!("{:>2}", n + 1)).cyan().bold(), vnab_core::text::pad(&it.title, width), style(&it.note).dim());
    }
    eprintln!(" {}", style(tr!("其他", "Other")).yellow().bold());
    eprintln!("   {} {}", style(format!("{:>2}", items.len() + 1)).cyan().bold(), tr!("切换游戏 / 工作目录", "Switch game / work folder"));
    eprintln!("   {} {}", style(format!("{:>2}", items.len() + 2)).cyan().bold(), tr!("资源浏览器（图形界面）", "Resource browser (GUI)"));
    eprintln!("   {} {}", style(format!("{:>2}", items.len() + 3)).cyan().bold(), tr!("立绘查看器（图形界面）", "Character viewer (GUI)"));
    eprintln!("   {} {}", style(" 0").cyan().bold(), tr!("退出", "Quit"));
    eprintln!("{}", style(&line).dim());
    eprintln!(
        "{}",
        style(tr!(
            "编号后可以加参数（如 3 --encoding gbk），“编号 -h”看这一项的参数；也可以直接输入完整命令。",
            "A number may be followed by arguments (e.g. 3 --encoding gbk); \"<number> -h\" shows its options; or type a full command."
        ))
        .dim()
    );
}

/// 构造针对指定游戏启动本程序 GUI 的参数：`gui [--viewer] <game> [-w <work>]`。
fn gui_args(root: &Path, work: Option<&Path>, viewer: bool) -> Vec<String> {
    let mut v = vec!["gui".to_owned()];
    if viewer {
        v.push("--viewer".to_owned());
    }
    v.push(root.display().to_string());
    if let Some(w) = work {
        v.push("-w".to_owned());
        v.push(w.display().to_string());
    }
    v
}

/// 以独立进程启动 `root` 的资源浏览器或立绘查看器（当前菜单保持运行）。
fn launch_gui(root: &Path, work: Option<&Path>, viewer: bool) {
    let started = std::env::current_exe().and_then(|exe| {
        let name = if cfg!(windows) { "vnab.exe" } else { "vnab" };
        std::process::Command::new(exe.with_file_name(name)).args(gui_args(root, work, viewer)).spawn()
    });
    match started {
        Ok(_) => eprintln!("{}", style(tr!("已在新窗口中打开", "Opened in a new window")).green()),
        Err(e) => eprintln!("{}", style(trf!("无法启动图形界面：{e}", "Cannot start the GUI: {e}")).red()),
    }
}

/// 生成当前选中游戏的全局参数。
fn globals(s: &Session) -> Vec<String> {
    let mut v = vec!["-g".to_owned(), s.game.root.display().to_string()];
    if let Some(w) = &s.work {
        v.extend(["-w".to_owned(), w.display().to_string()]);
    }
    v
}

pub fn run() -> anyhow::Result<()> {
    eprintln!("{}", style(tr!("vnab —— 视觉小说引擎资源工具", "vnab — visual novel engine resource tool")).bold());
    eprintln!("{}", style(tr!("游戏目录只读；所有输出都写在工作目录里。", "The game folder is read-only; all output goes to the work folder.")).dim());
    let Some(mut s) = choose_game()? else { return Ok(()) };
    let mut items = s.game.engine.menu();
    show(&s, &items);
    loop {
        let Some(line) = read_line(tr!("\n请选择（回车显示菜单）：", "\nChoose (Enter = show menu): ")) else { return Ok(()) };
        let args = split_args(&line);
        let Some(first) = args.first() else {
            show(&s, &items);
            continue;
        };
        let cmd: Vec<String> = match first.parse::<usize>() {
            Ok(0) => return Ok(()),
            Ok(n) if n == items.len() + 1 => {
                let Some(next) = choose_game()? else { return Ok(()) };
                s = next;
                items = s.game.engine.menu();
                show(&s, &items);
                continue;
            }
            Ok(n) if n == items.len() + 2 || n == items.len() + 3 => {
                launch_gui(&s.game.root, s.work.as_deref(), n == items.len() + 3);
                continue;
            }
            Ok(n) => {
                let Some(it) = n.checked_sub(1).and_then(|i| items.get(i)) else {
                    eprintln!("{}", style(tr!("没有这一项", "No such entry")).yellow());
                    continue;
                };
                // 用户已在编号后附加参数时跳过交互提问。
                let extra = if it.asks.is_empty() || args.len() > 1 {
                    Vec::new()
                } else {
                    let game = match s.open_game() {
                        Ok(g) => g,
                        Err(e) => {
                            crate::print_error(&e);
                            continue;
                        }
                    };
                    match answer(game.as_ref(), s.work.as_deref(), &it.asks)? {
                        Some(v) => v,
                        None => continue,
                    }
                };
                let shown: Vec<String> = it.args.iter().chain(&extra).map(|a| if a.contains(' ') { format!("\"{a}\"") } else { a.clone() }).collect();
                eprintln!("{}", style(trf!("这一项等于：vnab {} {}", "This entry equals: vnab {} {}", s.game.engine.id(), shown.join(" "))).dim());
                let mut c = globals(&s);
                c.extend(it.args.iter().cloned());
                c.extend(extra);
                c.extend(args.iter().skip(1).cloned());
                c
            }
            Err(_) => {
                // 完整命令行输入：允许省略开头可选的 "vnab" 与引擎 ID。
                let mut rest: &[String] = &args;
                if rest.first().is_some_and(|a| a.eq_ignore_ascii_case("vnab")) {
                    rest = rest.get(1..).unwrap_or_default();
                }
                if rest.first().is_some_and(|a| a.eq_ignore_ascii_case(s.game.engine.id())) {
                    rest = rest.get(1..).unwrap_or_default();
                }
                let has_game = rest.iter().any(|a| a == "-g" || a == "--game" || a.starts_with("-g=") || a.starts_with("--game="));
                let mut c = if has_game { Vec::new() } else { globals(&s) };
                c.extend(rest.iter().cloned());
                c
            }
        };
        if let Err(e) = crate::run_engine(s.game.engine, &cmd) {
            crate::print_error(&e);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn picks_by_number_and_name() {
        let c = vec![("bgm".to_owned(), "bgm.arc".to_owned()), ("cg".to_owned(), "cg.arc".to_owned()), ("sys".to_owned(), "sys.arc".to_owned())];
        assert_eq!(parse_picks("1, cg.arc 3", &c), Ok(vec![0, 1, 2]));
        assert!(parse_picks("CG，9", &c).unwrap_err().contains('9'));
        // 某项的名称恰好与另一项的序号相同。
        let n = vec![("2".to_owned(), "two".to_owned()), ("x".to_owned(), "x".to_owned())];
        assert!(parse_picks("2", &n).is_err() && parse_picks("1", &n) == Ok(vec![0]) && parse_picks("two", &n) == Ok(vec![0]));
    }

    #[test]
    fn gui_launch_arguments() {
        assert_eq!(gui_args(Path::new(r"D:\My Game"), None, false), vec!["gui", r"D:\My Game"]);
        assert_eq!(gui_args(Path::new(r"D:\g"), None, true), vec!["gui", "--viewer", r"D:\g"]);
        assert_eq!(gui_args(Path::new(r"D:\g"), Some(Path::new(r"E:\w")), true), vec!["gui", "--viewer", r"D:\g", "-w", r"E:\w"]);
    }

    #[test]
    fn splits_quoted() {
        assert_eq!(split_args(r#"3 -g "D:\a b" x"#), vec!["3", "-g", r"D:\a b", "x"]);
        assert_eq!(split_args(r#""""#), vec![""]);
    }
}
