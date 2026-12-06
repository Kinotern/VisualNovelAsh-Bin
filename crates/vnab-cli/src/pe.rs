//! `vnab pe <文件>`: 静态检测 PE 文件的基础信息、节表（含权限与熵）、导入/导出、版本信息、附加区与加壳状态，
//! 与 GUI 的 PE 检测页共用 `vnab_core::unpack::pe_inspect`。

use std::path::PathBuf;

use anyhow::Context as _;
use vnab_core::task::Sink as _;

use crate::term;

pub fn usage() -> &'static str {
    tr!("用法：vnab pe <PE 文件路径>", "Usage: vnab pe <PE file path>")
}

pub fn parse_args(args: &[String]) -> anyhow::Result<Option<PathBuf>> {
    let mut target: Option<PathBuf> = None;
    for a in args {
        match a.as_str() {
            "-h" | "--help" => return Ok(None),
            s if s.starts_with('-') => {
                anyhow::bail!("{}\n{}", trf!("vnab pe 未知参数：{s}", "vnab pe: unknown argument {s}"), usage());
            }
            pos => {
                anyhow::ensure!(target.is_none(), "{}\n{}", trf!("vnab pe 多余的参数：{pos}", "vnab pe: unexpected argument {pos}"), usage());
                target = Some(PathBuf::from(pos));
            }
        }
    }
    Ok(Some(target.with_context(|| usage().to_owned())?))
}

pub fn run(args: &[String]) -> anyhow::Result<bool> {
    let Some(path) = parse_args(args)? else {
        println!("{}", usage());
        return Ok(true);
    };
    anyhow::ensure!(path.is_file(), "{}", trf!("找不到文件：{}", "file not found: {}", path.display()));
    let rep = vnab_core::unpack::pe_inspect::inspect_file(&path)?;
    let name = path.file_name().map_or_else(|| path.display().to_string(), |n| n.to_string_lossy().into_owned());
    let term = term::Terminal::default();
    for rec in rep.to_log_records(&name) {
        term.record(&rec);
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(list: &[&str]) -> Vec<String> {
        list.iter().map(|x| (*x).to_owned()).collect()
    }

    #[test]
    fn parses_pe_args() {
        assert_eq!(parse_args(&s(&["game.exe"])).unwrap(), Some(PathBuf::from("game.exe")));
        assert_eq!(parse_args(&s(&["-h"])).unwrap(), None);
        assert!(parse_args(&s(&[])).is_err());
        assert!(parse_args(&s(&["a.exe", "b.exe"])).is_err());
        assert!(parse_args(&s(&["--bad"])).is_err());
    }
}
