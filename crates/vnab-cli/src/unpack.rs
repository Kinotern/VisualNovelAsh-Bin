//! `vnab unpack`: 静态识别并解开可执行文件保护壳（MPRESS / SdWrap / Enigma Virtual Box / Enigma Protector / SteamStub），
//! 与 GUI 右键解壳共用 `vnab_core::unpack`，只做静态处理，绝不运行目标程序，默认写到同目录 `<原名>.crack.exe` 且不覆盖已有文件。

use std::path::PathBuf;

use anyhow::Context as _;
use vnab_core::Task;
use vnab_core::task::Sink as _;

use crate::term;

#[derive(Debug, PartialEq, Eq)]
pub struct UnpackArgs {
    pub exe: PathBuf,
    pub out: Option<PathBuf>,
    pub info_only: bool,
}

pub fn usage() -> &'static str {
    tr!("用法：vnab unpack <exe> [-o <输出路径>] [--info]", "Usage: vnab unpack <exe> [-o <out>] [--info]")
}

pub fn parse_args(args: &[String]) -> anyhow::Result<Option<UnpackArgs>> {
    let mut exe: Option<PathBuf> = None;
    let mut out: Option<PathBuf> = None;
    let mut info_only = false;
    let mut seen_out = false;
    let mut seen_info = false;
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "-h" | "--help" => return Ok(None),
            "-o" | "--out" => {
                anyhow::ensure!(!seen_out, "{}", trf!("参数 {a} 重复指定", "argument {a} is given twice"));
                seen_out = true;
                let v = it.next().filter(|v| !v.starts_with('-') && !v.is_empty());
                out = Some(PathBuf::from(v.with_context(|| trf!("{a} 缺少输出路径", "{a} needs an output path"))?));
            }
            "--info" => {
                anyhow::ensure!(!seen_info, "{}", tr!("参数 --info 重复指定", "argument --info is given twice"));
                seen_info = true;
                info_only = true;
            }
            s if s.starts_with("-o=") || s.starts_with("--out=") => {
                anyhow::ensure!(!seen_out, "{}", tr!("参数 -o 重复指定", "argument -o is given twice"));
                seen_out = true;
                let rest = s.split_once('=').map_or("", |(_, r)| r);
                anyhow::ensure!(!rest.is_empty(), "{}", tr!("-o 缺少输出路径", "-o needs an output path"));
                out = Some(PathBuf::from(rest));
            }
            s if s.starts_with('-') => {
                anyhow::bail!("{}\n{}", trf!("vnab unpack 未知参数：{s}", "vnab unpack: unknown argument {s}"), usage());
            }
            pos => {
                anyhow::ensure!(exe.is_none(), "{}\n{}", trf!("vnab unpack 多余的参数：{pos}", "vnab unpack: unexpected argument {pos}"), usage());
                exe = Some(PathBuf::from(pos));
            }
        }
    }
    let exe = exe.with_context(|| usage().to_owned())?;
    Ok(Some(UnpackArgs { exe, out, info_only }))
}

pub fn run(args: &[String]) -> anyhow::Result<bool> {
    let Some(a) = parse_args(args)? else {
        println!("{}", usage());
        return Ok(true);
    };
    let term = term::Terminal::default();
    if a.info_only {
        anyhow::ensure!(a.exe.is_file(), "{}", trf!("找不到文件：{}", "file not found: {}", a.exe.display()));
        let rep = vnab_core::unpack::pe_inspect::inspect_file(&a.exe)?;
        let name = a.exe.file_name().map_or_else(|| a.exe.display().to_string(), |n| n.to_string_lossy().into_owned());
        for rec in rep.to_log_records(&name) {
            term.record(&rec);
        }
        return Ok(true);
    }

    let task = Task::new(term);
    crate::with_current(&task, || vnab_core::unpack::unpack_file(&a.exe, a.out.as_deref(), &task).and_then(|_| task.summary()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(list: &[&str]) -> Vec<String> {
        list.iter().map(|x| (*x).to_owned()).collect()
    }

    #[test]
    fn parses_unpack_args() {
        let a = parse_args(&s(&["game.exe"])).unwrap().unwrap();
        assert_eq!(a, UnpackArgs { exe: PathBuf::from("game.exe"), out: None, info_only: false });

        let b = parse_args(&s(&["game.exe", "-o", "out.exe", "--info"])).unwrap().unwrap();
        assert_eq!(b, UnpackArgs { exe: PathBuf::from("game.exe"), out: Some(PathBuf::from("out.exe")), info_only: true });
        assert!(parse_args(&s(&["-h"])).unwrap().is_none());

        assert!(parse_args(&s(&[])).is_err());
        assert!(parse_args(&s(&["a.exe", "b.exe"])).is_err());
        assert!(parse_args(&s(&["a.exe", "-o"])).is_err());
        assert!(parse_args(&s(&["a.exe", "--bogus"])).is_err());
        assert!(parse_args(&s(&["a.exe", "--info", "--info"])).is_err());
    }
}
