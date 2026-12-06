//! 命令行：子命令定义与分发。`Engine::run` 收到的是引擎 id 之后的参数。
//!
//! 输出、进度、取消都走 [`Task`]；交互菜单由 vnab-cli 按 [`menu`] 的条目生成。

mod help;
mod info;
mod int;
pub mod menu;
mod msg;
mod pic;
mod scr;
pub mod ui;

pub use pic::EXTS as PIC_EXTS;
pub use scr::{DATA_EXTS, SCR_EXTS};

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use vnab_core::Task;
use vnab_kit::cli::{Common, Tool};

use crate::game::Game;

/// 这个引擎的命令行。
pub const TOOL: Tool = Tool {
    id: "cs",
    parser: <Cli as clap::CommandFactory>::command,
    english: help::ENGLISH,
    game: ("游戏目录（里面有 .int 封包），游戏目录只读不写", "Game directory (contains .int archives); it is only read, never written"),
    encodings: (
        "编码：encoding_rs 的全部编码加 UTF-16LE / BE，可写名字（cp932、gbk、gb18030、big5、cp949、utf-8、windows-1252……）、WHATWG 标签（shift_jis、euc-kr、koi8-r……）或 Windows 代码页号（932、936、65001……）；读取编码默认 auto：逐个试 cp932、gbk、utf-8，几种都解得开时拿游戏自己的数据（剧本的说话人名对 startup.xml 的 <voice>）核对，唯一才认，否则报错，用 --encoding 指定；msg import --encoding、反汇编文本的 .encoding 行可以改写回编码",
        "Encodings: every encoding_rs encoding plus UTF-16LE / BE, by name (cp932, gbk, gb18030, big5, cp949, utf-8, windows-1252...), WHATWG label (shift_jis, euc-kr, koi8-r...) or Windows code page number (932, 936, 65001...); the read encoding defaults to auto: cp932, gbk and utf-8 are tried, and when several decode they are checked against the game's own data (the scenes' speaker names against the startup.xml <voice> entries); only a unique match is taken, otherwise it is an error and --encoding must be given; msg import --encoding and the .encoding line of disassembly change the write encoding",
    ),
};

#[derive(Parser)]
#[command(about = "vnab cs —— CatSystem2 引擎资源工具（INT 封包 / HG 图片 / CST 剧本 / KCS 脚本 / 文本 / 立绘）")]
pub struct Cli {
    #[command(flatten)]
    pub common: Common,
    /// 文件名密钥（十六进制）：游戏 exe 里没有 V_CODE2 资源、或几个 exe 的不同时指定
    #[arg(long, global = true, value_name = "密钥")]
    pub name_key: Option<String>,
    #[command(subcommand)]
    pub cmd: Cmd,
}

#[derive(Subcommand)]
pub enum Cmd {
    /// 显示游戏信息：文件名密钥、各封包的成员数与种类
    Info(vnab_kit::cli::InfoArgs),
    /// KIF 封包（.int）：列表、解包、回封、新建、文件名密钥
    #[command(subcommand)]
    Pak(int::IntCmd),
    /// 图片（HG-3 / HG-2）：导出 PNG、修好的 PNG 转回 HG、回封、立绘查看器
    #[command(subcommand)]
    Pic(pic::PicCmd),
    /// 脚本（CST / KCS / ANM / FES）：反汇编、回编
    #[command(subcommand)]
    Scr(scr::ScrCmd),
    /// 剧本文本：导出 ◇◆ 翻译文本、导入译文
    #[command(subcommand)]
    Msg(msg::MsgCmd),
    /// 数据（QDB / SET / cglist / KX2）：导出 TOML、导入回封
    #[command(subcommand)]
    Data(scr::DataCmd),
    /// 存档：导出成可读 TOML、写回
    #[command(subcommand)]
    Save(scr::SaveCmd),
}

/// 执行一条命令（引擎 id 之后的参数，含 `-g/-w/-j`）。帮助作为输出行返回，参数错误是 Err。
pub fn run(args: &[String], task: &Task) -> Result<()> {
    let Some(Cli { common, name_key, cmd }) = TOOL.open::<Cli>(args, task)? else { return Ok(()) };
    let mut game = Game::new(common.game.clone(), common.work.clone(), task)?;
    if let Some(k) = name_key {
        let hex = k.trim_start_matches("0x").trim_start_matches("0X");
        let v = u32::from_str_radix(hex, 16).ok().with_context(|| trf!("--name-key {k} 不是 32 位十六进制数", "--name-key {k} is not a 32-bit hex number"))?;
        game.set_key(crate::int::NameKey(v));
    }
    common.run(|| match cmd {
        Cmd::Info(a) => info::info(&mut game, &a),
        Cmd::Pak(c) => int::run(&mut game, c),
        Cmd::Pic(c) => pic::run(&mut game, c),
        Cmd::Scr(c) => scr::run_scr(&mut game, c),
        Cmd::Msg(c) => msg::run(&mut game, c),
        Cmd::Data(c) => scr::run_data(&mut game, c),
        Cmd::Save(c) => scr::run_save(&mut game, c),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| (*s).to_owned()).collect()
    }

    /// 样本游戏：命令写到临时工作目录（游戏目录不动）。反汇编 → 回编、导出 → 导入、双行文本导出 → 回注都没有改动，
    /// 所以不回封（archive\out 不出现）；解包一个封包再回封也没有改动。
    #[test]
    #[ignore = "需要样本游戏（VNAB_CS_SAMPLES）"]
    fn sample_commands_round_trip() {
        for root in crate::samples::games() {
            let tmp = crate::samples::temp_dir("cmd");
            let g = root.display().to_string();
            let w = tmp.0.display().to_string();
            let run = |rest: &[&str]| {
                eprintln!("vnab cs {rest:?}");
                let task = vnab_core::Task::silent();
                let mut a = args(&["-g", &g, "-w", &w]);
                a.extend(args(rest));
                super::run(&a, &task).unwrap_or_else(|e| panic!("{rest:?}: {e:#}"));
                assert!(task.errors().is_empty(), "{rest:?}: {:?}", task.errors());
            };
            run(&["info"]);
            run(&["scr", "export"]);
            run(&["scr", "import"]);
            run(&["data", "export"]);
            run(&["data", "import"]);
            run(&["msg", "export"]);
            run(&["msg", "import"]);
            assert!(!vnab_core::workplace::ARCHIVE_OUT.under(&tmp.0).exists(), "未改动的文本不应回封");
            // 最小的封包：解包、原样回封。
            let small = crate::game::archives(&root).unwrap().into_iter().min_by_key(|p| std::fs::metadata(p).map_or(u64::MAX, |m| m.len())).unwrap();
            let small = crate::game::file_name(&small);
            run(&["pak", "list", &small]);
            run(&["pak", "extract", &small]);
            run(&["pak", "pack", &small]);
            assert!(!vnab_core::workplace::ARCHIVE_OUT.under(&tmp.0).exists());
            // 几个引擎 exe 的表不同时要指定一个。
            let exe = crate::kcs::natives::engine_exes(&root).unwrap().into_iter().find(|(_, b)| crate::kcs::natives::exe_tables(b).is_ok()).unwrap().0;
            run(&["-j", "2", "scr", "natives", "--exe", &exe.display().to_string()]);
            assert!(vnab_core::workplace::ANALYSIS_NATIVES.under(&tmp.0).is_file());
        }
    }

    #[test]
    fn command_line() {
        let _ui = crate::UI_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        vnab_kit::cli::check(&TOOL, menu::entries).unwrap();
    }
}
