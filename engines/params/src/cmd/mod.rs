//! 命令行：`vnab params [-g 游戏] [-w 工作目录] [-j 线程] <命令> …`。
//!
//! [`run`] 收引擎 id 之后的参数，用 clap 的 `try_get_matches_from` 解析（不让 clap 自己退出）；`-h` 的帮助
//! 作为输出行交给 [`Task`]。输出、进度、取消、单项失败都走 [`Task`]。

mod exe;
pub mod game;
pub mod help;
mod info;
pub(crate) mod link;
pub mod menu;
pub(crate) mod msg;
pub(crate) mod params;
mod pic;
pub mod save;
pub mod scr;

use anyhow::Result;
use clap::{Parser, Subcommand};
use vnab_core::Task;
pub use vnab_kit::cli::size;
use vnab_kit::cli::{Common, Tool};

pub use game::{GameCtx, analyze, archives};
pub use link::PackArgs;

/// “N 张图”“N 条”这类数量：中文用给的量词（`张图`），英文给复数、数量是 1 时换成单数（[`vnab_core::log::noun`]）。
pub use vnab_kit::cli::qty;

/// 这个引擎的命令行。
pub const TOOL: Tool = Tool {
    id: "params",
    parser: <Cli as clap::CommandFactory>::command,
    english: help::ENGLISH,
    game: ("游戏目录（里面有 params.dat），游戏目录只读不写", "Game directory (contains params.dat); it is only read, never written"),
    encodings: (
        "编码：任何编码名、WHATWG 标签或 Windows 代码页号都认，如 cp932（= sjis、932）、gbk（= cp936、936）、gb18030、big5、cp949（= euc-kr）、utf-8（= 65001）、euc-jp、windows-1252、koi8-r、utf-16le；读取编码多数命令可写 auto（逐个试 cp932、gbk、utf-8，用游戏自己的数据核对，唯一才认）",
        "Encodings: any encoding name, WHATWG label or Windows code page number, e.g. cp932 (= sjis, 932), gbk (= cp936, 936), gb18030, big5, cp949 (= euc-kr), utf-8 (= 65001), euc-jp, windows-1252, koi8-r, utf-16le; most commands accept auto for input encodings (try cp932, gbk, utf-8, check against the game's own data, take the only match)",
    ),
};

#[derive(Parser)]
#[command(about = "vnab params —— アトリエかぐや「params 系」引擎资源工具（params.dat / LINK / scr / message.dat / 图片）")]
pub struct Cli {
    #[command(flatten)]
    pub common: Common,
    #[command(subcommand)]
    pub cmd: Cmd,
}

#[derive(Subcommand)]
pub enum Cmd {
    /// 显示游戏信息：各文件版本、封包、脚本与文本数量
    Info(vnab_kit::cli::InfoArgs),
    /// params.dat：导出 TOML、回封
    #[command(subcommand)]
    Params(params::ParamsCmd),
    /// LINK 封包（.arc）：列表、解包、回封
    #[command(subcommand)]
    Pak(link::LinkCmd),
    /// 脚本（.scr）：反汇编、回编
    #[command(subcommand)]
    Scr(scr::ScrCmd),
    /// 文本（message.dat）：导出 ◇◆ 文本、导入译文、按脚本拆分 / 合并
    #[command(subcommand)]
    Msg(msg::MsgCmd),
    /// 图片：导出 PNG、转回引擎格式、回封，图库、合成、查看器
    #[command(subcommand)]
    Pic(pic::PicCmd),
    /// 存档与系统数据（Save / Save_chs）：概要、导出 TOML、写回、全解锁
    #[command(subcommand)]
    Save(save::SaveCmd),
    /// 主程序（Start.exe）里写死的数据：静态提取、导出 TOML
    #[command(subcommand)]
    Exe(exe::ExeCmd),
}

/// 执行一条命令行（引擎 id 之后的参数）。
pub fn run(args: &[String], task: &Task) -> Result<()> {
    let Some(Cli { common, cmd }) = TOOL.open::<Cli>(args, task)? else { return Ok(()) };
    let mut game = GameCtx::new(common.game.clone(), common.work.clone())?;
    common.run(|| match cmd {
        Cmd::Info(a) => info::info(&mut game, &a, task),
        Cmd::Params(c) => params::run(&mut game, c, task),
        Cmd::Pak(c) => link::run(&mut game, c, task),
        Cmd::Scr(c) => scr::run(&mut game, c, task),
        Cmd::Msg(c) => msg::run(&mut game, c, task),
        Cmd::Pic(c) => pic::run(&mut game, c, task),
        Cmd::Save(c) => save::run(&mut game, c, task),
        Cmd::Exe(c) => exe::run(&mut game, c, task),
    })
}

/// 把 `text` 用空格补到 `width` 个显示宽度（中文字算 2）。
pub fn pad(text: &str, width: usize) -> String {
    vnab_core::text::pad(text, width)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn command_line() {
        let _ui = crate::test_lock();
        vnab_kit::cli::check(&TOOL, menu::entries).unwrap();
    }
}
