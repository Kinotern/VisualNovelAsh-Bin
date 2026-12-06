//! `vnab search`: 全局搜索（支持游戏虚拟路径、封包与普通目录），与 GUI 全局搜索共用 `vnab_core::search`，
//! 支持搜索字符串正则（`--regex` / `-E`）与搜索对象路径/文件名正则过滤（`--target` / `-t`，默认启用正则）。

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use anyhow::Context as _;
use vnab_core::Task;
use vnab_core::browse::EngineSettings;
use vnab_core::engine::{self, Game};
use vnab_core::log::{Cat, Group, Line};
use vnab_core::search::{self, PreparedQuery, Progress, Query, Where};

use crate::{term, with_current};

#[derive(Debug, PartialEq, Eq)]
pub struct SearchArgs {
    pub dir: PathBuf,
    pub query: Query,
    pub virtual_view: bool,
}

fn usage() -> &'static str {
    tr!(
        "用法：vnab search -g <目录> [关键词] [-E|--regex] [-t|--target <对象匹配>] [--no-target-regex] [--names] [--content] [--hex] [-s|--case] [--no-virtual] [--limit <条数>]",
        "Usage: vnab search -g <dir> [query] [-E|--regex] [-t|--target <pattern>] [--no-target-regex] [--names] [--content] [--hex] [-s|--case] [--no-virtual] [--limit <n>]"
    )
}

pub fn parse_args(args: &[String]) -> anyhow::Result<Option<SearchArgs>> {
    let mut dir: Option<PathBuf> = None;
    let mut text = String::new();
    let mut has_text = false;
    let mut regex = false;
    let mut target = String::new();
    let mut target_regex = true;
    let mut names = false;
    let mut content = false;
    let mut hex = false;
    let mut explicit_scope = false;
    let mut case_sensitive = false;
    let mut virtual_view = true;
    let mut limit: Option<usize> = None;

    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "-h" | "--help" => return Ok(None),
            "-g" | "--game" => {
                anyhow::ensure!(dir.is_none(), "{}", trf!("参数 {a} 重复指定", "argument {a} is given twice"));
                let v = it.next().filter(|v| !v.starts_with('-') && !v.is_empty());
                dir = Some(PathBuf::from(v.with_context(|| trf!("{a} 缺少目录路径", "{a} needs a directory"))?));
            }
            s if s.starts_with("-g=") || s.starts_with("--game=") => {
                anyhow::ensure!(dir.is_none(), "{}", tr!("参数 -g 重复指定", "argument -g is given twice"));
                let rest = s.split_once('=').map_or("", |(_, r)| r);
                anyhow::ensure!(!rest.is_empty(), "{}", tr!("-g 缺少目录路径", "-g needs a directory"));
                dir = Some(PathBuf::from(rest));
            }
            "-E" | "--regex" => regex = true,
            "-t" | "--target" => {
                let v = it.next().filter(|v| !v.is_empty()).with_context(|| trf!("{a} 缺少匹配模式", "{a} needs a pattern"))?;
                target = v.clone();
            }
            s if s.starts_with("-t=") || s.starts_with("--target=") => {
                target = s.split_once('=').map_or("", |(_, r)| r).to_owned();
            }
            "--no-target-regex" => target_regex = false,
            "--names" => {
                names = true;
                explicit_scope = true;
            }
            "--content" => {
                content = true;
                explicit_scope = true;
            }
            "--hex" => {
                hex = true;
                explicit_scope = true;
            }
            "-s" | "--case" => case_sensitive = true,
            "--no-virtual" => virtual_view = false,
            "--limit" => {
                let v = it.next().with_context(|| tr!("--limit 缺少数量参数", "--limit needs a number"))?;
                limit = Some(v.parse::<usize>().with_context(|| trf!("--limit 不是有效数字：{v}", "--limit is not a valid number: {v}"))?);
            }
            s if s.starts_with('-') => {
                anyhow::bail!("{}\n{}", trf!("vnab search 未知参数：{s}", "vnab search: unknown argument {s}"), usage());
            }
            pos => {
                anyhow::ensure!(!has_text, "{}\n{}", trf!("vnab search 多余的参数：{pos}", "vnab search: unexpected argument {pos}"), usage());
                text = pos.to_owned();
                has_text = true;
            }
        }
    }

    let dir = dir.with_context(|| usage().to_owned())?;
    if !explicit_scope {
        names = true;
        content = true;
    }
    let query = Query { text, regex, target, target_regex, names, content, hex, case: case_sensitive, limit };
    anyhow::ensure!(
        !query.text.trim().is_empty() || !query.target.trim().is_empty(),
        "{}",
        tr!("请提供搜索关键词或 --target 过滤条件", "provide a search query or --target filter")
    );
    Ok(Some(SearchArgs { dir, query, virtual_view }))
}

pub fn run(args: &[String]) -> anyhow::Result<bool> {
    let Some(a) = parse_args(args)? else {
        println!("{}", usage());
        return Ok(true);
    };
    // 打开游戏或封包前先校验正则语法。
    let _ = PreparedQuery::try_new(&a.query, None)?;
    anyhow::ensure!(a.dir.is_dir(), "{}", trf!("找不到目录：{}", "directory not found: {}", a.dir.display()));

    let task = Task::new(term::Terminal::default());
    with_current(&task, || {
        let (game, es): (Option<Arc<dyn Game>>, EngineSettings) = match engine::identify(&a.dir, &Task::silent())? {
            Some(id) => {
                let es = vnab_core::browse::engine_settings(&vnab_core::browse::browser_settings()?, id.engine.id())?;
                (Some(id.engine.open_task(&a.dir, &task)?), es)
            }
            None => (None, EngineSettings::default()),
        };
        let starts = match &game {
            Some(g) => search::starts(g, a.virtual_view),
            None => search::dir_starts(&a.dir),
        };
        let progress = Progress::default();
        let matched_files = AtomicUsize::new(0);
        let total_hits = AtomicUsize::new(0);
        let task_for_cb = task.clone();

        search::run_default(starts, game, &es, &a.query, &progress, &task, &|fh| {
            matched_files.fetch_add(1, Ordering::Relaxed);
            let hits_n = fh.hits.len() + fh.more;
            total_hits.fetch_add(hits_n, Ordering::Relaxed);
            let head = Line::info(Cat::Check, fh.shown.clone()).value(trf!("{hits_n} 处命中", "{hits_n} hits"));
            let mut lines = Vec::with_capacity(fh.hits.len() + usize::from(fh.more > 0));
            for h in &fh.hits {
                match h {
                    Where::Name => lines.push(tr!("文件名命中", "name match").to_owned()),
                    Where::Line { line, text } => lines.push(format!("{}: {text}", trf!("第 {} 行", "line {}", line + 1))),
                    Where::Offset { offset, form } => lines.push(format!("0x{offset:X} [{form}]")),
                }
            }
            if fh.more > 0 {
                lines.push(trf!("…… 另有 {} 处命中", "... and {} more hits", fh.more));
            }
            task_for_cb.put(Group::new(head).open().all().list(&lines));
        })?;

        let scanned = progress.files.load(Ordering::Relaxed);
        let mf = matched_files.load(Ordering::Relaxed);
        let th = total_hits.load(Ordering::Relaxed);
        let summary =
            trf!("搜索完成：扫描 {scanned} 个文件，命中 {mf} 个文件（共 {th} 处）", "Search done: scanned {scanned} files, matched {mf} files ({th} hits)");
        task.put(Line::ok(Cat::Check, summary).value(vnab_core::log::secs(task.secs())));
        Ok(())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(list: &[&str]) -> Vec<String> {
        list.iter().map(|x| (*x).to_owned()).collect()
    }

    #[test]
    fn parses_search_args_with_dual_regex() {
        let a = parse_args(&s(&["-g", "D:/game", "hello.*world", "-E", "-t", r"\.ks$", "--content", "-s"])).unwrap().unwrap();
        assert_eq!(a.dir, PathBuf::from("D:/game"));
        assert_eq!(a.query.text, "hello.*world");
        assert!(a.query.regex);
        assert_eq!(a.query.target, r"\.ks$");
        assert!(a.query.target_regex);
        assert!(!a.query.names);
        assert!(a.query.content);
        assert!(a.query.case);

        // 无关键字时仅按目标过滤列举
        let b = parse_args(&s(&["-g=D:/game", "-t", r"\.tlg$", "--no-target-regex", "--no-virtual"])).unwrap().unwrap();
        assert!(b.query.text.is_empty());
        assert!(!b.query.target_regex);
        assert!(!b.virtual_view);
        assert!(b.query.names && b.query.content);
        assert!(parse_args(&s(&["-h"])).unwrap().is_none());

        // 关键字与目标过滤均缺失时报错
        assert!(parse_args(&s(&["-g", "D:/game"])).is_err());
        assert!(parse_args(&s(&["foo"])).is_err());
        assert!(parse_args(&s(&["-g", "D:/game", "foo", "--bad"])).is_err());
    }
}
