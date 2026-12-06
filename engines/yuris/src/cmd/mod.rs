//! 命令行：`vnab yuris [-g 游戏目录] [-w 工作目录] [-j 线程数] <命令>`。
//! `-h` 是全部命令和参数（[`help::full`]，中英文跟界面语言）。
//!
//! | 命令 | 作用 | 输出（工作目录下） |
//! |---|---|---|
//! | `info` | 游戏概览：版本、密钥、虚拟路径规则、各封包 | — |
//! | `pak list [封包…]` | 列成员 | — |
//! | `pak extract [封包…]` | 解包 | `archive\unpack\<封包>\` |
//! | `pak pack [封包…]` | 回封：解包目录里与原成员不同的文件换进去 | `archive\out\<封包>.ypf`（连同记录 `.ypf.toml`，见 [`out`]） |
//! | `scr export [封包…]` | 脚本、数据表导出成可编辑文本（脚本按源文件路径命名） | `scr\txt\<封包>\ysbin\<源文件路径>.txt`、`data\txt\<封包>\ysbin\<表>.ybn.txt` |
//! | `scr import [封包…]` | `scr\wk`、`data\wk` 里的文本写回并回封 | `archive\out\` |
//! | `msg export [封包…]` | 翻译文本（◇◆ 双行）导出 | `msg\txt\<封包>\ysbin\<源文件路径>.txt` |
//! | `msg import [封包…]` | `msg\wk` 里的译文回注并回封 | `archive\out\` |
//! | `pic export [封包…]` | 图片导出 PNG | `pic\png\<封包>\<成员>.png` |
//! | `pic convert` | `pic\fix_finish` 里修好的 PNG 按原成员的格式转回 | `pic\new\<封包>\<成员>` |
//! | `pic import [封包…]` | `pic\new` 里的图换进去回封 | `archive\out\` |
//! | `pic gallery [--render]` | 图库清单 / 导出 | `gallery\{sprite,cg,other}\` |
//! | `save export` / `save import` | 存档解开 / 压回（读 `save\wk`） | `save\txt\<存档名>\` / `save\out\<存档名>` |
//! | `cfg export` / `cfg import` | 设置文件导出成文本 / 写回（读 `cfg\wk`） | `cfg\txt\` / `cfg\out\` |
//! | `pic viewer [--orig]` | 立绘查看器（图形界面） | — |
//!
//! 文本类导出写 `txt`（覆盖），写回读 `wk`：`wk` 里没有的先从 `txt` 复制一份（[`workplace::wk_dir`]），已有的不动。
//! 不写封包就是全部封包；这时有 update（`update*.ypf` 里有同名的）的脚本不处理，引擎也不用它们。

pub mod cfg;
pub mod help;
mod msg;
pub mod out;
pub mod sav;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use rayon::prelude::*;
use vnab_core::Task;
use vnab_core::encoding::Codepage;
use vnab_core::engine::{Ask, MenuEntry};
use vnab_core::log::{self, Cat, Group, Line, Pairs, Table, count, items, size};
use vnab_core::workplace::{self, ARCHIVE_OUT, ARCHIVE_UNPACK, CFG_OUT, PIC_NEW, PIC_PNG, SAVE_OUT, Text};
use vnab_kit::cli::{Back, Common, InfoArchive, InfoArgs, InfoFact, InfoReport, Tool, read_encoding, viewer};
use vnab_kit::pic::Shape;

use crate::game::Sources;
use crate::game::{self, Game, ext_of, stem};
use crate::ops::{self, Rebuilt};
use crate::ypf::Archive;
use crate::{fsx, images};
use out::Files;

/// 这个引擎的命令行。
pub const TOOL: Tool = Tool {
    id: "yuris",
    parser: <Cli as clap::CommandFactory>::command,
    english: help::ENGLISH,
    game: (
        "游戏目录（里面或它的 pac 子目录里有 *.ypf），游戏目录只读不写；默认当前目录",
        "Game directory (has *.ypf in it or its pac subdirectory); it is only read, never written; default: the current directory",
    ),
    encodings: (
        "编码：encoding_rs 的全部编码和 UTF-16LE/BE，写名字、别名、WHATWG 标签或 Windows 代码页号都行，如 cp932（= sjis、932）、gbk（= cp936、936）、gb18030、big5、cp949（= euc-kr）、utf-8（= 65001）、euc-jp、windows-1252、koi8-r、utf-16le；读取编码写 auto 是试出来的（全部正文都能解开、和引擎 exe 的双字节字符表匹配的唯一一种），定不下来时报错，要写明。不写封包就是游戏里的全部封包（脚本、图片按内容认）",
        "Encodings: every encoding_rs encoding plus UTF-16LE/BE, by name, alias, WHATWG label or Windows code page number, e.g. cp932 (= sjis, 932), gbk (= cp936, 936), gb18030, big5, cp949 (= euc-kr), utf-8 (= 65001), euc-jp, windows-1252, koi8-r, utf-16le; auto as a read encoding is found by trying (the only one under which all message text decodes and that matches the double-byte table of the engine executable); when that does not settle it, give it. Without archive names every archive of the game is used (scripts and images are recognized by content)",
    ),
};

#[derive(Parser)]
#[command(about = "vnab yuris —— YU-RIS 引擎资源工具（YPF 封包 / 脚本与数据表 / 翻译文本 / 图片 / 存档 / 图库）")]
struct Cli {
    #[command(flatten)]
    common: Common,
    /// 产品名（脚本密钥是它的 CRC32）；默认从引擎 exe 里读，无法读取或不匹配时才要写
    #[arg(long, global = true, value_name = "产品名")]
    product: Option<String>,
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// 游戏概览：版本、密钥、虚拟路径规则、各封包
    Info(InfoArgs),
    /// 封包（.ypf）：列成员、解包、回封
    #[command(subcommand)]
    Pak(PakCmd),
    /// 脚本和数据表：导出成可编辑文本、写回
    #[command(subcommand)]
    Scr(ScrCmd),
    /// 翻译文本（◇◆ 双行）：导出、回注
    #[command(subcommand)]
    Msg(msg::MsgCmd),
    /// 存档（.sd）：解开成变量、图片和内存存档，改完压回去
    #[command(subcommand)]
    Save(sav::SavCmd),
    /// 游戏目录里的设置文件（yscfg.dat、yssfs.dat）：导出成文本、写回
    #[command(subcommand)]
    Cfg(cfg::CfgCmd),
    /// 图片：导出 PNG、转回引擎格式、回封，图库清单，立绘查看器
    #[command(subcommand)]
    Pic(PicCmd),
}

#[derive(Subcommand)]
enum PakCmd {
    /// 列成员
    List {
        /// 封包名（如 ysbin）或 .ypf 文件，可多个；默认全部
        arcs: Vec<String>,
    },
    /// 解包到 <工作目录>\archive\unpack\<封包>\
    Extract {
        /// 封包名或 .ypf 文件，可多个；默认全部
        arcs: Vec<String>,
        /// 不解声音（OGG / WAV）
        #[arg(long)]
        skip_audio: bool,
        /// 只处理这个成员（成员名，脚本也可以写源文件路径，不分大小写），可写多次；默认全部
        #[arg(long, value_name = "成员")]
        only: Vec<String>,
        /// 只处理这个目录里的成员（封包里的目录或虚拟路径，脚本按源文件路径，不分大小写），可写多次；默认全部
        #[arg(long, value_name = "目录")]
        under: Vec<String>,
    },
    /// 回封：解包目录里与原成员不同的文件换进去，写到 <工作目录>\archive\out\
    Pack {
        /// 封包名或 .ypf 文件，可多个；默认解包目录里有的全部
        arcs: Vec<String>,
    },
}

#[derive(Subcommand)]
enum ScrCmd {
    /// 脚本、数据表导出成可编辑文本，写到 <工作目录>\scr\txt\<封包>\<成员>.txt（脚本按源文件路径命名），数据表写到 data\txt\<封包>\<成员>.txt
    Export {
        /// 封包名或 .ypf 文件，可多个；默认全部
        arcs: Vec<String>,
        /// 读取编码（auto 或任一编码名，如 cp932、gbk、utf-8、windows-1252、936），auto 为试出来的（全部正文都能解开、和引擎 exe 的双字节字符表匹配的唯一一种）
        #[arg(long, value_name = "编码", default_value = "auto")]
        encoding: String,
        /// 不写资源出处的注释
        #[arg(long)]
        raw: bool,
        /// 只处理这个成员（成员名，脚本也可以写源文件路径，不分大小写），可写多次；默认全部
        #[arg(long, value_name = "成员")]
        only: Vec<String>,
        /// 只处理这个目录里的成员（封包里的目录或虚拟路径，脚本按源文件路径，不分大小写），可写多次；默认全部
        #[arg(long, value_name = "目录")]
        under: Vec<String>,
    },
    /// scr\wk、data\wk 里改过的文本写回并回封到 <工作目录>\archive\out\（wk 里没有的先从 txt 复制）
    Import {
        /// 封包名或 .ypf 文件，可多个；默认全部
        arcs: Vec<String>,
        /// 写回编码（默认按文本里 .encoding 写的）
        #[arg(long, value_name = "编码")]
        encoding: Option<String>,
    },
}

#[derive(Subcommand)]
enum PicCmd {
    /// 图片导出 PNG，写到 <工作目录>\pic\png\<封包>\<成员>.png
    Export {
        /// 封包名或 .ypf 文件，可多个；默认全部封包里的图片
        arcs: Vec<String>,
        /// 只处理这个成员（成员名，脚本也可以写源文件路径，不分大小写），可写多次；默认全部
        #[arg(long, value_name = "成员")]
        only: Vec<String>,
        /// 只处理这个目录里的成员（封包里的目录或虚拟路径，脚本按源文件路径，不分大小写），可写多次；默认全部
        #[arg(long, value_name = "目录")]
        under: Vec<String>,
    },
    /// 转回引擎格式：pic\fix_finish\<封包>\<成员>.png 按原成员的格式转回，写到 <工作目录>\pic\new\<封包>\<成员>
    Convert {
        /// 只转这些图（封包/成员，如 cg/cg\bg\room.png，不分大小写），可写多次；默认 fix_finish 里的全部
        #[arg(long, value_name = "名字")]
        only: Vec<String>,
    },
    /// 用 pic\new 里的图替换原图，回封到 <工作目录>\archive\out\
    Import {
        /// 封包名或 .ypf 文件，可多个；默认全部
        arcs: Vec<String>,
    },
    /// 图库：按框架的定义列出立绘 / CG
    Gallery {
        /// 把每张图写到 <工作目录>\gallery\{sprite,cg,other}\（按查看器三页）
        #[arg(long)]
        render: bool,
        /// 读取编码（auto 或任一编码名，如 cp932、gbk、utf-8、windows-1252、936），auto 为试出来的（全部正文都能解开、和引擎 exe 的双字节字符表匹配的唯一一种）
        #[arg(long, value_name = "编码", default_value = "auto")]
        encoding: String,
    },
    /// 立绘查看器：图形界面
    Viewer {
        /// 只看原图（默认 pic\new 里有汉化图时显示它）
        #[arg(long)]
        orig: bool,
    },
}

/// 执行一个命令行（引擎 id 之后的参数）。
pub fn run(args: &[String], task: &Task) -> Result<()> {
    let Some(Cli { common, product, cmd }) = TOOL.open::<Cli>(args, task)? else { return Ok(()) };
    let game = Game::open_with(common.game.clone(), common.work.clone(), product.as_deref())?;
    common.run(|| dispatch(&game, cmd, task))
}

/// 在打开的游戏上执行一个命令。
fn dispatch(game: &Game, cmd: Cmd, task: &Task) -> Result<()> {
    match cmd {
        Cmd::Info(a) => info(game, &a, task),
        Cmd::Pak(PakCmd::List { arcs }) => pak_list(game, &arcs, task),
        Cmd::Pak(PakCmd::Extract { arcs, skip_audio, only, under }) => pak_extract(game, &arcs, skip_audio, &Pick { only, under }, task),
        Cmd::Pak(PakCmd::Pack { arcs }) => pak_pack(game, &arcs, task),
        Cmd::Scr(ScrCmd::Export { arcs, encoding, raw, only, under }) => scr_export(game, &arcs, read_encoding(&encoding)?, !raw, &Pick { only, under }, task),
        Cmd::Scr(ScrCmd::Import { arcs, encoding }) => scr_import(game, &arcs, encoding.as_deref().map(Codepage::parse).transpose()?, task),
        Cmd::Msg(cmd) => msg::run(game, cmd, task),
        Cmd::Save(cmd) => sav::run(game, cmd, task),
        Cmd::Cfg(cmd) => cfg::run(game, &cmd, task),
        Cmd::Pic(PicCmd::Export { arcs, only, under }) => pic_export(game, &arcs, &Pick { only, under }, task),
        Cmd::Pic(PicCmd::Convert { only }) => pic_convert(game, &only, task),
        Cmd::Pic(PicCmd::Import { arcs }) => pic_import(game, &arcs, task),
        Cmd::Pic(PicCmd::Gallery { render, encoding }) => gallery(game, render, read_encoding(&encoding)?, task),
        Cmd::Pic(PicCmd::Viewer { orig }) => viewer(&game.root, Some(&game.work), orig, task),
    }
}

/// 菜单提问用的列表名：全部封包、带声音的封包。
pub const CHOICE_ARCHIVES: &str = "archives";
pub const CHOICE_AUDIO: &str = "audio";

fn is_audio(name: &str) -> bool {
    matches!(ext_of(name).as_str(), "ogg" | "wav")
}

/// 菜单提问的选项：(参数值, 显示名)。
pub fn menu_choices(game: &Game, source: &str) -> Result<Vec<(String, String)>> {
    let item = |a: &Archive| (a.path.display().to_string(), game.rel(&a.path));
    match source {
        CHOICE_ARCHIVES => Ok(game.assets.archives.iter().map(|a| item(a)).collect()),
        CHOICE_AUDIO => Ok(game.assets.archives.iter().filter(|a| a.index.entries.iter().any(|e| is_audio(e.path()))).map(|a| item(a)).collect()),
        _ => anyhow::bail!("{}", trf!("没有叫 {source} 的选项列表", "no choice list named {source}")),
    }
}

/// 交互菜单的项。
pub fn menu() -> Vec<MenuEntry> {
    let item = |group: &str, title: &str, out: &str, note: &str, args: &[&str]| {
        let mut tail = String::new();
        if !out.is_empty() {
            tail.push_str(&format!("→ {out}"));
        }
        if !note.is_empty() {
            if !tail.is_empty() {
                tail.push_str("  ");
            }
            tail.push_str(&trf!("（{}）", "({})", note));
        }
        MenuEntry { group: group.to_owned(), title: title.to_owned(), note: tail, args: args.iter().map(|s| (*s).to_owned()).collect(), asks: Vec::new() }
    };
    let pick = |multi| Ask::Pick { prompt: tr!("封包", "archive").to_owned(), source: CHOICE_ARCHIVES.to_owned(), multi, flag: None };
    let skip_audio = Ask::YesNo {
        prompt: tr!("声音也解出来吗？", "Extract the audio too?").to_owned(),
        default: true,
        if_yes: Vec::new(),
        if_no: vec!["--skip-audio".to_owned()],
        only_when_all: true,
        when_any: Some(CHOICE_AUDIO.to_owned()),
    };
    let saves = tr!("存档与设置", "Saves and configuration");
    let (overview, archives, scripts, pictures) =
        (tr!("概览", "Overview"), tr!("封包", "Archives"), tr!("脚本与文本", "Scripts and text"), tr!("图片", "Images"));
    let (unpack, out) = (ARCHIVE_UNPACK.rel(), ARCHIVE_OUT.rel());
    vec![
        item(overview, tr!("游戏信息", "Game info"), "", tr!("版本、密钥、虚拟路径规则、各封包", "version, key, virtual path rules, archives"), &["info"]),
        item(archives, tr!("查看封包内容", "List archive contents"), "", tr!("成员、大小；先选一个封包", "members, sizes; pick one archive"), &["pak", "list"])
            .ask(pick(false)),
        item(archives, tr!("解包封包", "Extract archives"), &unpack, tr!("可选封包", "pick archives"), &["pak", "extract"]).ask(pick(true)).ask(skip_audio),
        item(archives, tr!("回封解包目录", "Repack extracted directories"), &out, tr!("只换改过的成员", "only changed members are replaced"), &["pak", "pack"]),
        item(scripts, tr!("脚本、数据表导出成文本", "Export scripts and tables to text"), &Text::Scr.txt().rel(), "", &["scr", "export"]),
        item(scripts, tr!("文本写回并回封", "Import text and repack"), &out, tr!("读 scr\\wk、data\\wk", "reads scr\\wk, data\\wk"), &["scr", "import"]),
        item(scripts, tr!("导出翻译文本", "Export translation text"), &Text::Msg.txt().rel(), tr!("◇◆ 双行", "◇◆ two-line"), &["msg", "export"]),
        item(
            scripts,
            tr!("译文回注并回封", "Inject translation and repack"),
            &out,
            tr!("读 msg\\wk；译成中文一般加 --encoding gbk", "reads msg\\wk; add --encoding gbk for Chinese"),
            &["msg", "import"],
        ),
        item(pictures, tr!("图片导出 PNG", "Export images to PNG"), &PIC_PNG.rel(), "", &["pic", "export"]),
        item(
            pictures,
            tr!("修好的 PNG 转回引擎格式", "Convert finished PNGs back to the engine format"),
            &PIC_NEW.rel(),
            tr!("读 pic\\fix_finish", "reads pic\\fix_finish"),
            &["pic", "convert"],
        ),
        item(pictures, tr!("用 pic\\new 的图回封", "Repack with the pictures in pic\\new"), &out, "", &["pic", "import"]),
        item(
            pictures,
            tr!("图库清单", "Gallery list"),
            "",
            tr!("加 --render 导出到 gallery\\{sprite,cg,other}", "add --render to export to gallery\\{sprite,cg,other}"),
            &["pic", "gallery"],
        ),
        item(pictures, tr!("立绘查看器", "Character viewer"), "", tr!("图形界面", "GUI"), &["pic", "viewer"]),
        item(
            saves,
            tr!("存档解开", "Decode saves"),
            &Text::Save.txt().rel(),
            tr!("变量、图片、内存存档", "variables, pictures, memory saves"),
            &["save", "export"],
        ),
        item(
            saves,
            tr!("改好的存档压回", "Encode edited saves"),
            &SAVE_OUT.rel(),
            tr!("读 save\\wk，不动游戏目录", "reads save\\wk; game directory untouched"),
            &["save", "import"],
        ),
        item(saves, tr!("设置文件导出成文本", "Export configuration files"), &Text::Cfg.txt().rel(), "yscfg.dat / yssfs.dat", &["cfg", "export"]),
        item(
            saves,
            tr!("改好的设置写回", "Write edited configuration"),
            &CFG_OUT.rel(),
            tr!("读 cfg\\wk，不动游戏目录", "reads cfg\\wk; game directory untouched"),
            &["cfg", "import"],
        ),
    ]
}

/// 引擎分析的一项：标签、值、依据（可以空着），要注意的标上 `warn`。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Fact {
    pub key: String,
    pub value: String,
    pub note: String,
    pub warn: bool,
}

/// 引擎分析（`info` 的键值块）：脚本、密钥、编码、框架、`yscfg.ybn` 的设置。各封包不在这里，见 [`archive_table`]。
pub fn analysis(game: &Game) -> Vec<Fact> {
    let mut out: Vec<Fact> = Vec::new();
    let mut put = |key: &str, value: String, note: &str| out.push(Fact { key: key.to_owned(), value, note: note.to_owned(), warn: false });
    match game.scripts(None) {
        Ok(s) => {
            put(tr!("脚本版本", "Script version"), s.version.number.to_string(), "");
            put(
                tr!("脚本", "Scripts"),
                trf!(
                    "{}，{}，{}",
                    "{}, {}, {}",
                    items(s.list.len(), "脚本", "scripts"),
                    items(s.commands.list.len(), "命令", "commands"),
                    items(s.labels.len(), "标签", "labels")
                ),
                "",
            );
            let from = match game.product(s.key) {
                Some((exe, name)) => trf!("{exe} 里的产品名“{name}”的 CRC32，高字节在前", "CRC32 of the product name \"{name}\" in {exe}, high byte first"),
                None => tr!("从脚本里读出来的或 --product 给的", "read from the scripts or given with --product").to_owned(),
            };
            put(tr!("脚本密钥", "Script key"), crate::io::hex(&s.key), &from);
            put(
                tr!("文本编码", "Text encoding"),
                s.cp.name().to_owned(),
                tr!(
                    "唯一能解开全部正文并且和引擎 exe 的双字节字符表匹配的编码",
                    "the only encoding that decodes all message text and matches the double-byte table of the engine executable"
                ),
            );
            let e = &s.eris;
            if e.folders.is_empty() {
                put(
                    tr!("资源目录", "Resource folders"),
                    tr!("没有 ERIS 框架的目录定义 — 脚本里的名字按路径找", "no ERIS folder definitions — script names are used as paths").to_owned(),
                    "",
                );
            } else {
                let list: Vec<String> = e.folders.iter().map(|(k, v)| format!("{k}={v}")).collect();
                put(tr!("资源目录", "Resource folders"), list.join(tr!("，", ", ")), tr!("ERIS 框架的目录定义", "ERIS folder definitions"));
                put(
                    tr!("框架定义", "Framework definitions"),
                    [
                        items(e.sprites.len(), "立绘目录", "sprite folders"),
                        items(e.voices.len(), "音声前缀", "voice prefixes"),
                        items(e.music.len(), "音乐别名", "music aliases"),
                        items(e.cg_groups.len(), "CG 鉴赏格", "CG groups"),
                        items(e.scenes.len(), "场景", "scenes"),
                        items(e.names.len(), "人名", "names"),
                    ]
                    .join(tr!("，", ", ")),
                    "",
                );
            }
            for p in &e.problems {
                out.push(Fact { key: tr!("框架", "Framework").to_owned(), value: p.clone(), warn: true, ..Fact::default() });
            }
        }
        Err(e) => {
            out.push(Fact {
                key: tr!("脚本", "Scripts").to_owned(), value: trf!("无法读取：{e:#}", "cannot be read: {e:#}"), warn: true, ..Fact::default()
            })
        }
    }
    let c = &game.assets.config;
    let mut put = |key: &str, value: String, warn: bool| out.push(Fact { key: key.to_owned(), value, note: "yscfg.ybn".to_owned(), warn });
    put(tr!("标题", "Title"), c.title.clone(), false);
    put(tr!("画面", "Screen"), format!("{}×{}", c.width, c.height), false);
    put(
        tr!("查找次序", "Lookup order"),
        if game.assets.loose_first { tr!("散文件优先", "loose files first") } else { tr!("封包优先", "archives first") }.to_owned(),
        false,
    );
    match c.image_exts() {
        Ok(exts) => put(tr!("图片扩展名", "Image extensions"), exts.join(" "), false),
        Err(e) => put(tr!("图片扩展名", "Image extensions"), trf!("无法读取：{e:#}", "cannot be read: {e:#}"), true),
    }
    match c.sound_exts() {
        Ok(exts) => put(tr!("声音扩展名", "Audio extensions"), exts.join(" "), false),
        Err(e) => put(tr!("声音扩展名", "Audio extensions"), trf!("无法读取：{e:#}", "cannot be read: {e:#}"), true),
    }
    out
}

/// 紧凑计数表达：中文用 `7 封包` / `1 200 成员`，英文自动处理单复数 `1 archive` / `7 archives`。
pub use vnab_kit::cli::qty;

fn dominant_ypf_version(archives: &[std::sync::Arc<Archive>]) -> Option<u32> {
    let mut counts: BTreeMap<u32, usize> = BTreeMap::new();
    for a in archives {
        *counts.entry(a.index.version).or_default() += 1;
    }
    counts.into_iter().max_by_key(|&(v, c)| (c, v)).map(|(v, _)| v)
}

fn dominant_codec(archives: &[std::sync::Arc<Archive>]) -> Option<crate::ypf::Codec> {
    let (mut zlib, mut snappy) = (0usize, 0usize);
    for a in archives {
        match a.codec {
            Some(crate::ypf::Codec::Zlib) => zlib += 1,
            Some(crate::ypf::Codec::Snappy) => snappy += 1,
            None => {}
        }
    }
    match (snappy, zlib) {
        (0, 0) => None,
        (s, z) if s >= z => Some(crate::ypf::Codec::Snappy),
        _ => Some(crate::ypf::Codec::Zlib),
    }
}

fn ypf_summary(archives: &[std::sync::Arc<Archive>]) -> Option<String> {
    let ver = dominant_ypf_version(archives)?;
    let layout = archives.iter().find(|a| a.index.version == ver).map(|a| a.index.layout)?;
    Some(trf!("YPF 0x{:X} · 名称 XOR 0x{:02X} · {}", "YPF 0x{:X} · name XOR 0x{:02X} · {}", ver, layout.key, layout.checks.short_label()))
}

/// 控制台概览与 `info` 共用的封包汇总表：列序遵循名称(左) → 数值(右>) → 标签(左)；
/// 全无 update 时隐藏 `update` 列，仅混合多 YPF 版本时追加 `版本` 列。
fn overview_archive_table(game: &Game) -> Table {
    let mut rows = Vec::with_capacity(game.assets.archives.len());
    let mut any_update = false;
    let first_ver = game.assets.archives.first().map(|a| a.index.version);
    let mixed_ver = game.assets.archives.iter().any(|a| Some(a.index.version) != first_ver);
    for (i, a) in game.assets.archives.iter().enumerate() {
        let updated = (0..a.index.entries.len()).filter(|&k| game.assets.shadowed(i, k)).count();
        any_update |= updated > 0;
        rows.push((
            log::path(&a.path, &[&game.root]),
            a.index.entries.len(),
            updated,
            a.len(),
            a.codec.map_or(tr!("无", "None"), |c| c.label()).to_owned(),
            format!("0x{:X}", a.index.version),
        ));
    }
    let mut cols: Vec<&str> = vec![tr!("封包", "Archive"), tr!("成员>", "Members>")];
    if any_update {
        cols.push("update>");
    }
    cols.push(tr!("大小>", "Size>"));
    cols.push(tr!("压缩", "Compression"));
    if mixed_ver {
        cols.push(tr!("版本", "Version"));
    }
    let mut table = Table::new(&cols);
    for (path, members, updated, bytes, codec, ver) in rows {
        let mut r = vec![path, count(members)];
        if any_update {
            r.push(count(updated));
        }
        r.push(size(bytes));
        r.push(codec);
        if mixed_ver {
            r.push(ver);
        }
        table.row(r);
    }
    table
}

/// 资源浏览器打开游戏时的结构化概览：顶栏徽章、悬停卡片、精简键值对与对齐封包表。
pub fn overview(game: &Game) -> Vec<(String, String)> {
    use vnab_core::log::overview;

    let mut out = Vec::new();
    let scripts_res = game.scripts(None);
    let version_num = scripts_res.as_ref().ok().map(|s| s.version.number).or_else(|| dominant_ypf_version(&game.assets.archives));
    let codec = dominant_codec(&game.assets.archives);
    let n_arc = game.assets.archives.len();
    let (total_members, total_updated) = archive_counts(game);

    let badge = match (version_num, codec) {
        (Some(v), Some(c)) => format!("YU-RIS · {v} · {}", c.label()),
        (Some(v), None) => format!("YU-RIS · {v}"),
        (None, Some(c)) => format!("YU-RIS · {}", c.label()),
        (None, None) => "YU-RIS".to_owned(),
    };
    let title = match version_num {
        Some(v) => format!("YU-RIS {v}"),
        None => "YU-RIS".to_owned(),
    };
    let mut summary_parts = Vec::new();
    if let Some(c) = codec {
        summary_parts.push(c.label().to_owned());
    } else if let Some(v) = version_num {
        summary_parts.push(format!("v{v}"));
    }
    summary_parts.push(qty(n_arc, "封包", "archives"));
    if total_updated > 0 {
        summary_parts.push(qty(total_updated, "update", "updates"));
    }
    let summary = summary_parts.join(" · ");

    let c = &game.assets.config;
    let lookup_short = if game.assets.loose_first { tr!("散文件优先", "Loose files first") } else { tr!("封包优先", "Archives first") };
    let ypf_info = ypf_summary(&game.assets.archives);
    let pak_val = match &ypf_info {
        Some(y) => format!("{y} · {lookup_short}"),
        None => lookup_short.to_owned(),
    };

    let mut pairs: Vec<(String, String)> = Vec::new();
    let mut warnings: Vec<String> = Vec::new();
    let mut key_and_cp: Option<(String, String)> = None;

    if !c.title.is_empty() {
        pairs.push((tr!("标题", "Title").to_owned(), c.title.clone()));
    }
    if c.width > 0 || c.height > 0 {
        pairs.push((tr!("画面", "Screen").to_owned(), format!("{}×{}", c.width, c.height)));
    }
    pairs.push((tr!("封包", "Archives").to_owned(), pak_val));
    match &scripts_res {
        Ok(s) => {
            let cp_name = s.cp.name().to_owned();
            pairs.push((
                tr!("脚本", "Scripts").to_owned(),
                format!(
                    "v{} · {} · {} · {} · {cp_name}",
                    s.version.number,
                    qty(s.list.len(), "脚本", "scripts"),
                    qty(s.commands.list.len(), "命令", "commands"),
                    qty(s.labels.len(), "标签", "labels"),
                ),
            ));
            let key_hex = format!("0x{}", crate::io::hex(&s.key));
            let enc_val = match game.product(s.key) {
                Some((exe, name)) => trf!("YSTB XOR {key_hex}（{exe} \"{name}\"）", "YSTB XOR {key_hex} ({exe} \"{name}\")"),
                None => trf!("YSTB XOR {key_hex}（脚本推导）", "YSTB XOR {key_hex} (derived from scripts)"),
            };
            key_and_cp = Some((format!("YSTB XOR {key_hex}"), cp_name));
            pairs.push((tr!("加密", "Encryption").to_owned(), enc_val));

            let e = &s.eris;
            let fw = if e.folders.is_empty() {
                tr!("无 ERIS 定义", "No ERIS definitions").to_owned()
            } else {
                let mut parts = vec![qty(e.folders.len(), "目录", "folders")];
                if !e.sprites.is_empty() {
                    parts.push(qty(e.sprites.len(), "立绘", "sprites"));
                }
                if !e.cg_groups.is_empty() {
                    parts.push(qty(e.cg_groups.len(), "CG 组", "CG groups"));
                }
                if !e.scenes.is_empty() {
                    parts.push(qty(e.scenes.len(), "场景", "scenes"));
                }
                if !e.names.is_empty() {
                    parts.push(qty(e.names.len(), "人名", "names"));
                }
                trf!("ERIS（{}）", "ERIS ({})", parts.join(" · "))
            };
            pairs.push((tr!("框架", "Framework").to_owned(), fw));
            for p in &e.problems {
                warnings.push(p.clone());
            }
        }
        Err(e) => {
            warnings.push(trf!("脚本无法读取：{e:#}", "Scripts cannot be read: {e:#}"));
        }
    }
    if let Err(e) = c.image_exts() {
        warnings.push(trf!("图片扩展名无法读取：{e:#}", "Image extensions cannot be read: {e:#}"));
    }
    if let Err(e) = c.sound_exts() {
        warnings.push(trf!("声音扩展名无法读取：{e:#}", "Audio extensions cannot be read: {e:#}"));
    }

    // 顶栏引擎徽章悬停卡片：精简 4–6 行技术摘要。
    let mut tip_lines = vec![badge.clone()];
    let title_screen = match (!c.title.is_empty(), c.width > 0 || c.height > 0) {
        (true, true) => Some(format!("{} · {}×{}", c.title, c.width, c.height)),
        (true, false) => Some(c.title.clone()),
        (false, true) => Some(format!("{}×{}", c.width, c.height)),
        (false, false) => None,
    };
    if let Some(line) = title_screen {
        tip_lines.push(line);
    }
    if let Some((key_label, cp_name)) = &key_and_cp {
        tip_lines.push(trf!("密钥：{} · 编码：{}", "Key: {} · Encoding: {}", key_label, cp_name));
    }
    let arc_tip = if total_updated > 0 {
        trf!(
            "封包：{} · {}（{}）",
            "Archives: {} · {} ({})",
            qty(n_arc, "封包", "archives"),
            qty(total_members, "成员", "members"),
            qty(total_updated, "update", "updates"),
        )
    } else {
        trf!("封包：{} · {}", "Archives: {} · {}", qty(n_arc, "封包", "archives"), qty(total_members, "成员", "members"))
    };
    tip_lines.push(arc_tip);
    tip_lines.push(trf!("查找：{}", "Lookup: {}", lookup_short));
    if let Some(first_warn) = warnings.first() {
        tip_lines.push(trf!("警告：{}", "Warning: {}", first_warn));
    }

    overview::push_badge(&mut out, badge);
    overview::push_title(&mut out, title);
    overview::push_summary(&mut out, summary);
    if !warnings.is_empty() {
        overview::push_warn_level(&mut out);
    }
    overview::push_tip(&mut out, tip_lines.join("\n"));

    for (k, v) in pairs {
        overview::push_pair(&mut out, k, v);
    }
    for w in warnings {
        overview::push_warn_pair(&mut out, tr!("警告", "Warning"), w);
    }
    if !game.assets.archives.is_empty() {
        overview::push_table(&mut out, &overview_archive_table(game));
    }
    out
}

/// 全部封包的成员数、有 update 的成员数。
pub(crate) fn archive_counts(game: &Game) -> (usize, usize) {
    let a = &game.assets;
    let members = a.archives.iter().map(|x| x.index.entries.len()).sum();
    let updated = a.archives.iter().enumerate().map(|(i, x)| (0..x.index.entries.len()).filter(|&k| a.shadowed(i, k)).count()).sum();
    (members, updated)
}

/// 每个封包一行：封包、版本、成员、update（有 update 的成员数）、大小、名字异或、换位表、校验、压缩。
pub fn archive_table(game: &Game) -> Table {
    let mut t = Table::new(&[
        tr!("封包", "Archive"),
        tr!("版本", "Version"),
        tr!("成员>", "Members>"),
        "update>",
        tr!("大小>", "Size>"),
        tr!("名字异或", "Name XOR"),
        tr!("换位表", "Swap table"),
        tr!("校验", "Checksums"),
        tr!("压缩", "Compression"),
    ]);
    for (i, a) in game.assets.archives.iter().enumerate() {
        let l = &a.index.layout;
        let updated = (0..a.index.entries.len()).filter(|&k| game.assets.shadowed(i, k)).count();
        t.row([
            log::path(&a.path, &[&game.root]),
            format!("0x{:X}", a.index.version),
            count(a.index.entries.len()),
            count(updated),
            size(a.len()),
            format!("0x{:02X}", l.key),
            l.swaps.label().to_owned(),
            l.checks.label().to_owned(),
            a.codec.map_or(tr!("无", "none"), |c| c.label()).to_owned(),
        ]);
    }
    t
}

fn info(game: &Game, args: &InfoArgs, task: &Task) -> Result<()> {
    if args.toml {
        let mut report = InfoReport {
            engine: "yuris".to_owned(),
            title: game::file_name(&game.root),
            game_dir: game.root.clone(),
            work_dir: game.work.clone(),
            extra_columns: vec![
                ("version".to_owned(), tr!("版本", "Version").to_owned(), false),
                ("swap_table".to_owned(), tr!("换位表", "Swap table").to_owned(), false),
                ("checksums".to_owned(), tr!("校验", "Checksums").to_owned(), false),
                ("compression".to_owned(), tr!("压缩", "Compression").to_owned(), false),
            ],
            ..InfoReport::default()
        };
        for f in analysis(game) {
            report.facts.push(InfoFact::new(f.key, f.value).note(f.note).warn(f.warn));
        }
        for (i, a) in game.assets.archives.iter().enumerate() {
            let l = &a.index.layout;
            let updated = (0..a.index.entries.len()).filter(|&k| game.assets.shadowed(i, k)).count();
            let mut extra = BTreeMap::new();
            extra.insert("version".to_owned(), format!("0x{:X}", a.index.version));
            extra.insert("swap_table".to_owned(), l.swaps.label().to_owned());
            extra.insert("checksums".to_owned(), l.checks.label().to_owned());
            extra.insert("compression".to_owned(), a.codec.map_or(tr!("无", "None"), |c| c.label()).to_owned());
            report.archives.push(InfoArchive {
                path: log::path(&a.path, &[&game.root]),
                members: a.index.entries.len(),
                updated,
                size: a.len(),
                encryption: format!("0x{:02X}", l.key),
                extra,
            });
        }
        return report.emit(args, task);
    }

    let mut kv = Pairs::new(game::file_name(&game.root));
    kv.add(tr!("游戏目录", "Game dir"), game::file_name(&game.root)).full = game.root.display().to_string();
    let work_shown = log::path(&game.work, &[&game.root]);
    let work_val = if game.work.exists() { work_shown } else { trf!("{work_shown}（未创建）", "{work_shown} (not created)") };
    kv.add(tr!("工作目录", "Work dir"), work_val).full = game.work.display().to_string();

    let scripts_res = game.scripts(None);
    let ver_str = scripts_res.as_ref().ok().map(|s| format!("v{}", s.version.number));
    let engine_val = match (ver_str, ypf_summary(&game.assets.archives)) {
        (Some(v), Some(y)) => trf!("YU-RIS {v}（{y}）", "YU-RIS {v} ({y})"),
        (Some(v), None) => format!("YU-RIS {v}"),
        (None, Some(y)) => trf!("YU-RIS（{y}）", "YU-RIS ({y})"),
        (None, None) => "YU-RIS".to_owned(),
    };
    kv.add(tr!("引擎", "Engine"), engine_val);

    let c = &game.assets.config;
    if !c.title.is_empty() {
        kv.add(tr!("标题", "Title"), c.title.clone());
    }
    if c.width > 0 || c.height > 0 {
        kv.add(tr!("画面", "Screen"), format!("{}×{}", c.width, c.height));
    }
    let lookup = if game.assets.loose_first { tr!("散文件优先", "Loose files first") } else { tr!("封包优先", "Archives first") };
    kv.add(tr!("查找", "Lookup"), trf!("{lookup}（yscfg.ybn）", "{lookup} (yscfg.ybn)"));

    let mut ext_parts = Vec::new();
    let mut warn_rows: Vec<(&str, String)> = Vec::new();
    match c.image_exts() {
        Ok(exts) if !exts.is_empty() => ext_parts.push(trf!("图 {}", "img {}", exts.join(" "))),
        Ok(_) => {}
        Err(e) => warn_rows.push((tr!("图片扩展名", "Image extensions"), trf!("无法读取：{e:#}", "cannot be read: {e:#}"))),
    }
    match c.sound_exts() {
        Ok(exts) if !exts.is_empty() => ext_parts.push(trf!("音 {}", "audio {}", exts.join(" "))),
        Ok(_) => {}
        Err(e) => warn_rows.push((tr!("声音扩展名", "Audio extensions"), trf!("无法读取：{e:#}", "cannot be read: {e:#}"))),
    }
    if !ext_parts.is_empty() {
        kv.add(tr!("扩展名", "Extensions"), ext_parts.join(" · "));
    }

    match &scripts_res {
        Ok(s) => {
            kv.add(
                tr!("脚本", "Scripts"),
                format!(
                    "{} · {} · {} · {}",
                    qty(s.list.len(), "脚本", "scripts"),
                    qty(s.commands.list.len(), "命令", "commands"),
                    qty(s.labels.len(), "标签", "labels"),
                    s.cp.name()
                ),
            );
            let key_hex = format!("0x{}", crate::io::hex(&s.key));
            let enc = match game.product(s.key) {
                Some((exe, name)) => trf!("YSTB XOR {key_hex}（{exe} \"{name}\" CRC32）", "YSTB XOR {key_hex} ({exe} \"{name}\" CRC32)"),
                None => trf!("YSTB XOR {key_hex}（脚本推导）", "YSTB XOR {key_hex} (derived from scripts)"),
            };
            kv.add(tr!("加密", "Encryption"), enc);

            let e = &s.eris;
            let fw = if e.folders.is_empty() {
                tr!("无 ERIS 定义", "No ERIS definitions").to_owned()
            } else {
                let mut parts = vec!["ERIS".to_owned(), qty(e.folders.len(), "目录", "folders")];
                if !e.sprites.is_empty() {
                    parts.push(qty(e.sprites.len(), "立绘", "sprites"));
                }
                if !e.voices.is_empty() {
                    parts.push(qty(e.voices.len(), "音声前缀", "voice prefixes"));
                }
                if !e.music.is_empty() {
                    parts.push(qty(e.music.len(), "音乐", "music"));
                }
                if !e.cg_groups.is_empty() {
                    parts.push(qty(e.cg_groups.len(), "CG 组", "CG groups"));
                }
                if !e.scenes.is_empty() {
                    parts.push(qty(e.scenes.len(), "场景", "scenes"));
                }
                if !e.names.is_empty() {
                    parts.push(qty(e.names.len(), "人名", "names"));
                }
                parts.join(" · ")
            };
            kv.add(tr!("框架", "Framework"), fw);
            for p in &e.problems {
                warn_rows.push((tr!("框架", "Framework"), p.clone()));
            }
        }
        Err(e) => warn_rows.push((tr!("脚本", "Scripts"), trf!("无法读取：{e:#}", "cannot be read: {e:#}"))),
    }
    for (k, v) in warn_rows {
        kv.add(k, v).warn = true;
    }
    task.put(kv);

    let n_arc = game.assets.archives.len();
    let (total_members, total_updated) = archive_counts(game);
    let members_val = if total_updated > 0 {
        trf!("{}（{}）", "{} ({})", qty(total_members, "成员", "members"), qty(total_updated, "update", "updates"))
    } else {
        qty(total_members, "成员", "members")
    };
    if n_arc > 0 {
        let head = Line::info(Cat::Read, qty(n_arc, "封包", "archives")).value(members_val.clone());
        let mut g = Group::new(head).with(overview_archive_table(game));
        if args.all {
            g = g.all().open();
        }
        task.put(g);
    }
    task.total(Line::ok(Cat::Overview, format!("{} · {members_val}", qty(n_arc, "封包", "archives"))));
    Ok(())
}

fn pak_list(game: &Game, arcs: &[String], task: &Task) -> Result<()> {
    let (mut archives, mut total) = (0usize, 0usize);
    for a in game.pick(arcs)? {
        task.check()?;
        let arc = game.archive(a)?;
        let sources = game.sources(Some(a))?;
        // 成员 | 大小> | 压缩 | [源文件] | [update]
        let rows: Vec<[String; 5]> = arc
            .index
            .entries
            .iter()
            .enumerate()
            .map(|(i, e)| {
                let name = e.path();
                let source = crate::assets::script_id(name).and_then(|id| sources.path(id)).map(str::to_owned).unwrap_or_default();
                [
                    name.to_owned(),
                    size(u64::from(e.size)),
                    e.compression_label(arc.codec, arc.index.version).to_owned(),
                    source,
                    game.assets.update_of(a, i).unwrap_or_default(),
                ]
            })
            .collect();
        let (any_source, any_update) = (rows.iter().any(|r| !r[3].is_empty()), rows.iter().any(|r| !r[4].is_empty()));
        let mut cols = vec![tr!("成员", "Member"), tr!("大小>", "Size>"), tr!("压缩", "Compression")];
        if any_source {
            cols.push(tr!("源文件", "Source"));
        }
        if any_update {
            cols.push("update");
        }
        let mut t = Table::new(&cols);
        for [name, len, comp, source, update] in rows {
            let mut r = vec![name, len, comp];
            if any_source {
                r.push(source);
            }
            if any_update {
                r.push(update);
            }
            t.row(r);
        }
        let label = trf!("{}（YPF 0x{:X}）", "{} (YPF 0x{:X})", log::path(&arc.path, &[&game.root]), arc.index.version);
        let head = Line::info(Cat::List, label).full_path(&arc.path).value(qty(arc.index.entries.len(), "成员", "members"));
        task.put(Group::new(head).all().open().with(t));
        archives += 1;
        total += arc.index.entries.len();
    }
    task.total(Line::ok(Cat::List, format!("{} · {}", qty(archives, "封包", "archives"), qty(total, "成员", "members"))));
    Ok(())
}

/// 选哪些成员：`--only`（点名）和 `--under`（一个目录里的）；都没写就是全部。
#[derive(Debug, Default, Clone)]
pub struct Pick {
    pub only: Vec<String>,
    pub under: Vec<String>,
}

impl Pick {
    /// 没有点名成员（`--under` 选的目录照样跳过有 update 的，和不写一样）。
    pub fn is_empty(&self) -> bool {
        self.only.is_empty()
    }

    /// 写了 `--only` 或 `--under`。
    pub fn filtered(&self) -> bool {
        !self.only.is_empty() || !self.under.is_empty()
    }

    /// 指定了 `--only` / `--under` 但一个成员都没匹配时报错。
    pub fn ensure_matched(&self, matched: usize) -> Result<()> {
        if self.filtered() && matched == 0 {
            let parts: Vec<String> = self.only.iter().map(|s| format!("--only {s}")).chain(self.under.iter().map(|s| format!("--under {s}"))).collect();
            anyhow::bail!("{}", trf!("没有匹配任何成员（{}）", "no member matched ({})", parts.join(", ")));
        }
        Ok(())
    }
}

/// “N 个脚本和表”：英文区分单复数（`1 script or table` / `N scripts and tables`）。
pub(crate) fn scripts_tables(n: usize) -> String {
    if vnab_core::i18n::zh() {
        items(n, "脚本和表", "")
    } else if n == 1 {
        "1 script or table".to_owned()
    } else {
        format!("{} scripts and tables", count(n))
    }
}

/// 选中了这个成员没有：`--only` 写成员名、显示路径或脚本清单里的源文件路径都行；`--under` 是这几种名字所在的目录
/// （封包里的目录、虚拟路径里的目录）。两样都没写就是全部。
fn wanted(pick: &Pick, sources: &Sources, name: &str) -> bool {
    use crate::ypf::normal;
    if pick.only.is_empty() && pick.under.is_empty() {
        return true;
    }
    let source = crate::assets::script_id(name).and_then(|id| sources.path(id)).map(normal);
    let names: Vec<String> = [Some(normal(name)), Some(normal(&sources.shown(name))), source].into_iter().flatten().collect();
    let below = |dir: &String| {
        let d = normal(dir);
        let d = d.trim_end_matches('\\');
        names.iter().any(|n| n.len() > d.len() && n.starts_with(d) && n.as_bytes().get(d.len()) == Some(&b'\\'))
    };
    pick.only.iter().any(|o| names.contains(&normal(o))) || pick.under.iter().any(below)
}

/// 成员名 → 解包目录下的路径；拒绝空段、`.`、`..`、Windows 非法字符、控制字符、段尾点/空格及保留设备名。
pub fn member_path(dir: &Path, name: &str) -> Result<PathBuf> {
    let mut p = dir.to_path_buf();
    let mut any = false;
    for part in name.split(['\\', '/']) {
        anyhow::ensure!(
            part != "." && part != ".." && vnab_core::fsx::check_path_part(part).is_ok(),
            "{}",
            trf!("成员名 {name} 不能当文件名", "member name {name} cannot be used as a file name")
        );
        p.push(part);
        any = true;
    }
    anyhow::ensure!(any, "{}", trf!("成员名 {name} 不能当文件名", "member name {name} cannot be used as a file name"));
    Ok(p)
}

/// 路径相对谁写：工作目录、游戏目录（[`log::path`]）。
pub(crate) fn bases(game: &Game) -> [&Path; 2] {
    [&game.work, &game.root]
}

fn pak_extract(game: &Game, arcs: &[String], skip_audio: bool, only: &Pick, task: &Task) -> Result<()> {
    let (mut archives, mut total, mut matched) = (0, 0, 0);
    for a in game.pick(arcs)? {
        task.check()?;
        let arc = game.archive(a)?;
        let sources = game.sources(Some(a))?;
        let skip = |i: usize| skip_audio && arc.index.entries.get(i).is_some_and(|e| is_audio(e.path()));
        let files = Files::new(&game.at(ARCHIVE_UNPACK), arc, 0..arc.index.entries.len(), member_path)?;
        let picked: Vec<usize> = (0..arc.index.entries.len()).filter(|&i| wanted(only, &sources, &game.assets.member_path(a, i)) && !skip(i)).collect();
        if picked.is_empty() {
            continue;
        }
        matched += picked.len();
        task.stage(&stem(&arc.path), picked.len() as u64);
        let done: Vec<bool> = picked
            .into_par_iter()
            .map(|i| {
                let name = game.assets.member_path(a, i);
                let r = task.each(&name, || fsx::write(files.path(i)?, &arc.read(i)?));
                task.advance(1);
                r.map(|v| v.is_some())
            })
            .collect::<Result<_, _>>()?;
        let ok = done.iter().filter(|d| **d).count();
        task.end(Line::ok(Cat::Unpack, stem(&arc.path)).to(&files.dir, &bases(game)).value(qty(ok, "成员", "members")));
        archives += 1;
        total += ok;
    }
    only.ensure_matched(matched)?;
    task.total(Line::ok(Cat::Unpack, format!("{} · {}", qty(archives, "封包", "archives"), qty(total, "成员", "members"))));
    task.summary()
}

/// 回封一类命令的合计：写了几个封包、这次换了几个成员。
#[derive(Debug, Default)]
struct Packs {
    written: usize,
    changed: usize,
}

impl Packs {
    fn add(&mut self, p: Option<out::Packed>) {
        if let Some(p) = p.filter(|p| p.written) {
            self.written += 1;
            self.changed += p.changed;
        }
    }

    fn total(&self, cat: Cat, task: &Task) {
        task.total(Line::ok(cat, trf!("{} · 替换 {}", "{} · {} replaced", qty(self.written, "封包", "archives"), qty(self.changed, "成员", "members"))));
    }
}

fn pak_pack(game: &Game, arcs: &[String], task: &Task) -> Result<()> {
    let mut plans = Vec::new();
    let mut failed = 0usize;
    for a in game.pick(arcs)? {
        task.check()?;
        let arc = game.archive(a)?;
        let Some(list) = Files::new(&game.at(ARCHIVE_UNPACK), arc, 0..arc.index.entries.len(), member_path)?.present()? else { continue };
        task.stage(&stem(&arc.path), list.len() as u64);
        let changes: Vec<Option<Option<Change>>> = list
            .into_par_iter()
            .map(|(i, file)| {
                let r = task.each(game.assets.member_path(a, i), || {
                    let new = fsx::read(&file)?;
                    Ok(if new == arc.read(i)? { None } else { Some((i, new)) })
                });
                task.advance(1);
                r
            })
            .collect::<Result<_, _>>()?;
        let bad = changes.iter().filter(|c| c.is_none()).count();
        failed += bad;
        task.end_quiet();
        if bad == 0 {
            plans.push(out::plan(game, arc, "pak", changes.into_iter().flatten().flatten().collect())?);
        }
    }
    out::stop_on_failures(failed, Cat::Pack, task)?;
    let mut packs = Packs::default();
    for p in out::commit_all(game, plans, task)? {
        packs.add(Some(p));
    }
    packs.total(Cat::Pack, task);
    task.summary()
}

/// 引擎按名字读的数据表。
const TABLES: [&str; 7] = ["ysc", "yse", "yst", "yst_list", "ysl", "ysv", "yscfg"];

/// 是不是引擎当脚本、数据表读的（它只按这些名字读）。
fn is_script(name: &str) -> bool {
    use crate::ypf::normal;
    crate::assets::script_id(name).is_some() || TABLES.iter().any(|t| normal(name) == format!("ysbin\\{t}.ybn"))
}

/// 封包里的脚本和数据表：没指定封包时，有 update 的不算。
pub(crate) fn script_members(game: &Game, a: usize, all: bool, only: &Pick) -> Result<Vec<usize>> {
    let arc = game.archive(a)?;
    let sources = game.sources(Some(a))?;
    let names = arc.index.entries.iter().map(|e| e.path()).enumerate();
    let keep = |(i, n): &(usize, &str)| is_script(n) && wanted(only, &sources, n) && !(all && only.is_empty() && game.assets.shadowed(a, *i));
    Ok(names.filter(keep).map(|x| x.0).collect())
}

/// 导出时按读取编码解不出的字节：(文本, 几处)，最后一起报。
#[derive(Debug, Default)]
pub struct Undecoded(std::sync::Mutex<Vec<(String, usize)>>);

impl Undecoded {
    pub fn check(&self, name: &str, text: &str) {
        let n = crate::chars::undecodable_count(text);
        if n > 0
            && let Ok(mut l) = self.0.lock()
        {
            l.push((name.to_owned(), n));
        }
    }

    /// 编码警告。写回的真实行为：写回编码和读取编码相同（默认）时 `{\xHH}` 还原成原字节（`vnab_core::encoding::encode`），
    /// 所以是 [`Back::Restored`]；换写回编码（`write`）时这些字节换不过去、报错（`crate::asm::recode_bytes`），另写一行注意。
    /// `read` 是导出时指定读取编码的选项。
    pub fn report(self, cp: Codepage, read: &str, task: &Task) {
        let mut list = self.0.into_inner().unwrap_or_else(std::sync::PoisonError::into_inner);
        if list.is_empty() {
            return;
        }
        list.sort();
        let n = list.iter().map(|x| x.1).sum();
        let detail: Vec<String> = list.iter().map(|(f, k)| trf!("{f} — {} 处", "{f} — {}", count(*k))).collect();
        vnab_kit::cli::undecodable(task, n, cp.name(), Back::SameEncoding, read, &detail);
    }
}

fn scr_export(game: &Game, arcs: &[String], read: Option<Codepage>, notes: bool, only: &Pick, task: &Task) -> Result<()> {
    let (mut archives, mut total_scr, mut total_data, mut matched) = (0, 0, 0, 0);
    let undecoded = Undecoded::default();
    for a in game.pick(arcs)? {
        task.check()?;
        let arc = game.archive(a)?;
        let list = script_members(game, a, arcs.is_empty(), only)?;
        if list.is_empty() {
            continue;
        }
        matched += list.len();
        let (scripts, sources) = (game.scripts_of(a, read)?, game.sources(Some(a))?);
        let files = TextFiles::new(game, Draft::Txt, a, list.iter().copied())?;
        task.stage(&stem(&arc.path), list.len() as u64);
        let done: Vec<Option<bool>> = list
            .into_par_iter()
            .map(|i| {
                let name = game.assets.member_path(a, i);
                let is_scr = crate::assets::script_id(&name).is_some();
                let r = task.each(sources.shown(&name), || -> Result<()> {
                    let text = ops::to_text(&name, &arc.read(i)?, &scripts, &game.assets, notes)?;
                    undecoded.check(&sources.shown(&name), &text);
                    fsx::write(files.path(i)?, text.as_bytes())
                });
                task.advance(1);
                r.map(|v| v.map(|()| is_scr))
            })
            .collect::<Result<_, _>>()?;
        let ok_scr = done.iter().filter(|d| **d == Some(true)).count();
        let ok_data = done.iter().filter(|d| **d == Some(false)).count();
        task.end(Line::ok(Cat::Export, stem(&arc.path)).to(&files.scr.dir, &bases(game)).value(scripts_and_tables(ok_scr, ok_data)));
        archives += 1;
        total_scr += ok_scr;
        total_data += ok_data;
    }
    only.ensure_matched(matched)?;
    task.total(Line::ok(Cat::Export, format!("{} · {}", qty(archives, "封包", "archives"), scripts_and_tables(total_scr, total_data))));
    undecoded.report(game.encoding(read)?, "scr export --encoding", task);
    task.summary()
}

fn scripts_and_tables(scripts: usize, tables: usize) -> String {
    match (scripts, tables) {
        (s, 0) => qty(s, "脚本", "scripts"),
        (0, t) => qty(t, "数据表", "data tables"),
        (s, t) => format!("{} · {}", qty(s, "脚本", "scripts"), qty(t, "数据表", "data tables")),
    }
}

/// 文本的哪一份：导出的原稿（`txt`）或工作稿（`wk`，写回读这里）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Draft {
    Txt,
    Wk,
}

impl Draft {
    fn of(self, t: Text) -> workplace::Dir {
        match self {
            Draft::Txt => t.txt(),
            Draft::Wk => t.wk(),
        }
    }
}

/// 脚本按源文件路径命名的文本（`base` 是工作目录里放各封包的目录）。
fn script_files(game: &Game, base: &Path, a: usize, members: impl IntoIterator<Item = usize>) -> Result<Files> {
    let sources = game.sources(Some(a))?;
    Files::new(base, game.archive(a)?, members, |dir, name| member_path(dir, &sources.text(name)))
}

/// 反汇编的文本：脚本在 `scr\…`，数据表在 `data\…`（都按 [`Sources::text`] 命名）。
pub(crate) struct TextFiles {
    pub scr: Files,
    pub data: Files,
}

impl TextFiles {
    pub fn new(game: &Game, copy: Draft, a: usize, members: impl IntoIterator<Item = usize>) -> Result<Self> {
        let (scr, data): (Vec<usize>, Vec<usize>) = members.into_iter().partition(|&i| crate::assets::script_id(&game.assets.member_path(a, i)).is_some());
        Ok(Self { scr: script_files(game, &game.at(copy.of(Text::Scr)), a, scr)?, data: script_files(game, &game.at(copy.of(Text::Data)), a, data)? })
    }

    pub fn path(&self, i: usize) -> Result<&Path> {
        self.scr.path(i).or_else(|_| self.data.path(i))
    }

    /// 两处都有的（[`Files::present`]）；两处都没有目录是 None。
    pub fn present(&self) -> Result<Option<Vec<(usize, PathBuf)>>> {
        Ok(match (self.scr.present()?, self.data.present()?) {
            (None, None) => None,
            (a, b) => Some(a.into_iter().chain(b).flatten().collect()),
        })
    }
}

/// 写回前准备工作稿（[`workplace::wk_dir`]：wk 里没有的从 txt 复制，已有的不动）。`only` 是一个封包（`<封包>` 子目录），
/// None 是整个目录。`texts` 里没有文件的那几类跳过；一类都没有报错（先导出）。
pub(crate) fn prepare(game: &Game, texts: &[Text], only: Option<usize>, task: &Task) -> Result<()> {
    let sub = match only {
        Some(a) => PathBuf::from(stem(&game.archive(a)?.path)),
        None => PathBuf::new(),
    };
    let has = |t: Text| -> Result<bool> {
        Ok(!workplace::files_under(&workplace::join_rel(&game.at(t.txt()), &sub)?)?.is_empty()
            || !workplace::files_under(&workplace::join_rel(&game.at(t.wk()), &sub)?)?.is_empty())
    };
    let mut any = false;
    for &t in texts {
        if has(t)? {
            workplace::wk_dir(&game.work, t, &sub, task)?;
            any = true;
        }
    }
    if !any && let Some(&t) = texts.first() {
        // 两边都没有：照 wk_dir 的说法报错。
        workplace::wk_dir(&game.work, t, &sub, task)?;
    }
    Ok(())
}

/// 写回命令要读的工作稿：点名的封包各自准备（没有就报错），没点名就整个目录。
fn prepare_for(game: &Game, texts: &[Text], arcs: &[String], task: &Task) -> Result<()> {
    if arcs.is_empty() {
        return prepare(game, texts, None, task);
    }
    for a in game.pick(arcs)? {
        prepare(game, texts, Some(a), task)?;
    }
    Ok(())
}

/// 编回的成员 → 封包里的序号和新内容（和原来不同的），连同标签表的更新。
fn finish(arc: &Archive, r: Rebuilt, cp: Codepage) -> Result<BTreeMap<usize, Vec<u8>>> {
    let ysl_path = "ysbin\\ysl.ybn";
    let at = arc.index.find(ysl_path);
    let ysl = at.map(|i| arc.read(i)).transpose()?;
    let name = at.map(|i| arc.entry(i).map(|e| e.path().to_owned())).transpose()?.unwrap_or_else(|| ysl_path.to_owned());
    let mut out = BTreeMap::new();
    for (path, b) in r.finish(&name, ysl.as_deref(), cp)? {
        let i = arc.index.find(&path).with_context(|| path.clone())?;
        if arc.read(i)? != b {
            out.insert(i, b);
        }
    }
    Ok(out)
}

fn path_key(p: &Path) -> String {
    p.to_string_lossy().replace('/', "\\").to_lowercase()
}

/// 校验并组装一个封包的脚本文本与数据表文本，生成待落盘的 [`out::Plan`]（不写 `wk` 也不写 `archive\out`）。
/// `override_file` 可传入内存中的单个目标文件（供界面保存前校验，避免无效编辑污染工作稿）。
pub(crate) fn plan_scripts(
    game: &Game, a: usize, write: Option<Codepage>, override_file: Option<(&Path, &str)>, task: &Task,
) -> Result<Option<(Option<out::Plan>, usize)>> {
    plan_scripts_with(game, a, write, &game::KeyOverride::Default, override_file, task)
}

/// 同 [`plan_scripts`]，支持传入脚本密钥覆盖（供 GUI 设置）。
pub(crate) fn plan_scripts_with(
    game: &Game, a: usize, write: Option<Codepage>, key_ov: &game::KeyOverride, override_file: Option<(&Path, &str)>, task: &Task,
) -> Result<Option<(Option<out::Plan>, usize)>> {
    let arc = game.archive(a)?;
    let members = script_members(game, a, false, &Pick::default())?;
    let wk = TextFiles::new(game, Draft::Wk, a, members.iter().copied())?;
    if let Some((saved, new_text)) = override_file {
        let want = path_key(saved);
        let target = members
            .iter()
            .copied()
            .find(|&i| wk.path(i).is_ok_and(|p| path_key(p) == want))
            .with_context(|| trf!("{} 不匹配封包 {} 里的脚本或数据表", "{} does not match any script or table in {}", saved.display(), arc.name()))?;
        let target_name = game.assets.member_path(a, target);
        let target_is_script = crate::assets::script_id(&target_name).is_some();
        let single_read = if target_is_script { Some(crate::asm::encoding_of(new_text)?) } else { None };
        let fast_single = match (target_is_script, write, single_read) {
            (true, None, _) | (false, None, _) => true,
            (true, Some(w), Some(r)) => w == r,
            _ => false,
        };
        if fast_single {
            let sources = game.sources(Some(a))?;
            let old = arc.read(target)?;
            task.stage(&stem(&arc.path), 1);
            if !crate::script::is_ystb(&old) {
                let done = task.each(sources.text(&target_name), || crate::tables::Table::compile(new_text, write))?;
                task.advance(1);
                let Some(new_bytes) = done else {
                    task.end_quiet();
                    return Ok(Some((None, 1)));
                };
                let target_bytes = (new_bytes != old).then_some(new_bytes);
                let plan = out::plan_patch(game, arc, "scr", target, target_bytes, None)?;
                task.end_quiet();
                return Ok(Some((Some(plan), 0)));
            }
            let scripts = game.scripts_of_with(a, single_read, key_ov)?;
            let done = task.each(sources.text(&target_name), || ops::assemble_one(&target_name, &old, new_text, &scripts, write))?;
            task.advance(1);
            let Some(item) = done else {
                task.end_quiet();
                return Ok(Some((None, 1)));
            };
            let new_bytes = item.done.context(tr!("脚本回编失败", "failed to rebuild script"))?;
            let target_bytes = (new_bytes != old).then_some(new_bytes);
            let ysl_update = item.all_labels.as_ref().map(|(sid, labels)| out::YslPatch {
                ysl_idx: arc.index.find("ysbin\\ysl.ybn"),
                script_id: *sid,
                labels: labels.as_slice(),
                cp: scripts.cp,
                moved: item.moved_labels.is_some(),
            });
            let plan = out::plan_patch(game, arc, "scr", target, target_bytes, ysl_update)?;
            task.end_quiet();
            return Ok(Some((Some(plan), 0)));
        }
    }
    let texts: Vec<(usize, String)> = match override_file {
        None => {
            let Some(list) = wk.present()? else { return Ok(None) };
            list.into_iter().map(|(i, p)| Ok((i, fsx::read_text(&p)?))).collect::<Result<_>>()?
        }
        Some((saved, new_text)) => {
            let want = path_key(saved);
            let target = members
                .iter()
                .copied()
                .find(|&i| wk.path(i).is_ok_and(|p| path_key(p) == want))
                .with_context(|| trf!("{} 不匹配封包 {} 里的脚本或数据表", "{} does not match any script or table in {}", saved.display(), arc.name()))?;
            let mut map: BTreeMap<usize, String> = BTreeMap::new();
            if let Some(list) = wk.present()? {
                for (i, p) in list {
                    if i != target {
                        map.insert(i, fsx::read_text(&p)?);
                    }
                }
            }
            let txt = TextFiles::new(game, Draft::Txt, a, members.iter().copied())?;
            if let Some(list) = txt.present()? {
                for (i, p) in list {
                    if i != target && !map.contains_key(&i) {
                        map.insert(i, fsx::read_text(&p)?);
                    }
                }
            }
            map.insert(target, new_text.to_owned());
            map.into_iter().collect()
        }
    };
    // 读取编码是脚本文本里写的那种（都要一样）。
    let is_text = |i: usize| crate::assets::script_id(&game.assets.member_path(a, i)).is_some();
    let read = texts.iter().find(|(i, _)| is_text(*i)).map(|(_, t)| crate::asm::encoding_of(t)).transpose()?;
    let (scripts, sources) = (game.scripts_of_with(a, read, key_ov)?, game.sources(Some(a))?);
    task.stage(&stem(&arc.path), texts.len() as u64);
    let assembled: Vec<Option<ops::AssembledItem>> = texts
        .par_iter()
        .map(|(i, text)| {
            let name = game.assets.member_path(a, *i);
            let done = task.each(sources.text(&name), || ops::assemble_one(&name, &arc.read(*i)?, text, &scripts, write));
            task.advance(1);
            done
        })
        .collect::<Result<_, _>>()?;
    let failed = assembled.iter().filter(|x| x.is_none()).count();
    if failed > 0 {
        task.end_quiet();
        return Ok(Some((None, failed)));
    }
    let mut r = Rebuilt::default();
    for item in assembled.into_iter().flatten() {
        r.push_assembled(item);
    }
    r.convert(&scripts, write)?;
    let changes = finish(arc, r, scripts.cp)?;
    task.end_quiet();
    Ok(Some((Some(out::plan(game, arc, "scr", changes)?), 0)))
}

fn scr_import(game: &Game, arcs: &[String], write: Option<Codepage>, task: &Task) -> Result<()> {
    prepare_for(game, &[Text::Scr, Text::Data], arcs, task)?;
    let mut plans = Vec::new();
    let mut failed = 0usize;
    for a in game.pick(arcs)? {
        task.check()?;
        if let Some((plan, bad)) = plan_scripts(game, a, write, None, task)? {
            failed += bad;
            if let Some(p) = plan {
                plans.push(p);
            }
        }
    }
    out::stop_on_failures(failed, Cat::Import, task)?;
    let mut packs = Packs::default();
    for p in out::commit_all(game, plans, task)? {
        packs.add(Some(p));
    }
    packs.total(Cat::Import, task);
    task.summary()
}

/// 封包里的图片与 YSMV 影片成员（按内容认种类；图片单张导出 PNG，`.ymv` 导出为帧序列目录）。
fn pic_members(arc: &Archive, only: &Pick) -> Result<Vec<(usize, Shape)>> {
    let list: Vec<Option<(usize, Shape)>> = (0..arc.index.entries.len())
        .into_par_iter()
        .map(|i| {
            let name = arc.entry(i)?.path();
            if !wanted(only, &Sources::default(), name) {
                return Ok(None);
            }
            let head = arc.head(i, 32)?;
            if images::detect(&head).is_some() {
                Ok(Some((i, Shape::Single)))
            } else if head.starts_with(crate::movies::MAGIC) {
                Ok(Some((i, Shape::Folder)))
            } else {
                Ok(None)
            }
        })
        .collect::<Result<_>>()?;
    Ok(list.into_iter().flatten().collect())
}

/// 图片成员的 PNG：`<成员>.png`（[`workplace::png_name`]）。
fn png_path(dir: &Path, name: &str) -> Result<PathBuf> {
    member_path(dir, &workplace::png_name(name))
}

fn pic_export(game: &Game, arcs: &[String], only: &Pick, task: &Task) -> Result<()> {
    workplace::make_pic_dirs(&game.work)?;
    let (mut archives, mut total, mut matched) = (0, 0, 0);
    for a in game.pick(arcs)? {
        task.check()?;
        let arc = game.archive(a)?;
        let mut pics = pic_members(arc, only)?;
        // 不写封包就是全部：有 update 的不处理。
        if arcs.is_empty() && only.is_empty() {
            pics.retain(|&(i, _)| !game.assets.shadowed(a, i));
        }
        if pics.is_empty() {
            continue;
        }
        matched += pics.len();
        let shapes: BTreeMap<usize, Shape> = pics.iter().copied().collect();
        let files = Files::new(&game.at(PIC_PNG), arc, pics.iter().map(|&(i, _)| i), |dir, name| {
            let idx = arc.index.find(name);
            if idx.and_then(|i| shapes.get(&i).copied()) == Some(Shape::Folder) { member_path(dir, name) } else { png_path(dir, name) }
        })?;
        task.stage(&stem(&arc.path), pics.len() as u64);
        let done: Vec<bool> = pics
            .par_iter()
            .map(|&(i, shape)| {
                let name = game.assets.member_path(a, i);
                let r = task.each(&name, || -> Result<()> {
                    let b = arc.read(i)?;
                    match shape {
                        Shape::Single => {
                            // PNG 原样写出，其余解码再编。
                            let png = if images::detect(&b) == Some(images::Format::Png) { b } else { images::to_png(&images::decode(&b)?)? };
                            fsx::write(files.path(i)?, &png)
                        }
                        Shape::Folder => {
                            let st = Path::new(&name).file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
                            crate::movies::export_dir(&b, files.path(i)?, &st)?;
                            Ok(())
                        }
                    }
                });
                task.advance(1);
                r.map(|v| v.is_some())
            })
            .collect::<Result<_, _>>()?;
        let ok = done.iter().filter(|d| **d).count();
        task.end(Line::ok(Cat::Export, stem(&arc.path)).to(&files.dir, &bases(game)).value(qty(ok, "张图", "images")));
        archives += 1;
        total += ok;
    }
    only.ensure_matched(matched)?;
    task.info(
        Cat::Note,
        tr!(
            "修图流程：pic\\png → pic\\fix_pre → pic\\fix_finish，然后执行 pic convert 与 pic import",
            "Workflow: pic\\png -> pic\\fix_pre -> pic\\fix_finish, then run pic convert and pic import"
        ),
    );
    task.total(Line::ok(Cat::Export, format!("{} · {}", qty(archives, "封包", "archives"), qty(total, "张图", "images"))));
    task.summary()
}

/// 要换的成员：(序号, 新内容)。
type Change = (usize, Vec<u8>);

/// 修好的 PNG 按原成员的格式转回：(转回的字节, 和原图一样)。原来就是 PNG 的原样放；和原图一样的放原来的字节。
fn convert_one(old: &[u8], png: Vec<u8>, label: &str) -> Result<(Vec<u8>, bool)> {
    anyhow::ensure!(images::detect(&png) == Some(images::Format::Png), "{}", trf!("{label} 不是 PNG 文件", "{label} is not a PNG file"));
    let new = images::decode(&png).with_context(|| label.to_owned())?;
    if images::decode(old)? == new {
        return Ok((old.to_vec(), true));
    }
    let keep_png = images::detect(old) == Some(images::Format::Png);
    Ok((if keep_png { png } else { images::encode_like(&new, old)? }, false))
}

/// `pic\fix_finish` → `pic\new`：原成员从游戏的封包里读（支持单张图片及 YSMV 影片帧目录）。
fn pic_convert(game: &Game, only: &[String], task: &Task) -> Result<()> {
    let members = |key: &str| -> Result<Option<Vec<(String, Shape)>>> {
        let Some(a) = game.archive_by_key(key) else { return Ok(None) };
        let arc = game.archive(a)?;
        let list = pic_members(arc, &Pick::default())?;
        Ok(Some(list.into_iter().map(|(i, shape)| Ok((arc.entry(i)?.path().to_owned(), shape))).collect::<Result<_>>()?))
    };
    let jobs = vnab_kit::pic::finished(&game.work, only, members)?;
    let c = vnab_kit::pic::convert(
        &game.work,
        &jobs,
        |j| {
            let a = game.archive_by_key(&j.archive).with_context(|| trf!("游戏里没有封包 {}", "the game has no archive {}", j.archive))?;
            let arc = game.archive(a)?;
            let i = arc.index.find(&j.member).with_context(|| trf!("{} 里没有 {}", "{} has no {}", arc.name(), j.member))?;
            let old = arc.read(i)?;
            match j.shape {
                Shape::Single => convert_one(&old, fsx::read(&j.path)?, &j.path.display().to_string()),
                Shape::Folder => crate::movies::rebuild_from_dir(Some(&old), &j.path),
            }
        },
        task,
    )?;
    task.info(Cat::Note, tr!("下一步：vnab yuris pic import", "Next: vnab yuris pic import"));
    task.total(Line::ok(Cat::Import, trf!("转回 {}", "converted {}", qty(c.outputs.len(), "张图", "images"))).to(&game.at(PIC_NEW), &bases(game)));
    task.summary()
}

/// `pic\new` 里的图换进各自的封包，回封到 `archive\out`。pic\new 里有游戏里没有的封包、封包里没有的成员：报错，什么都不写。
fn pic_import(game: &Game, arcs: &[String], task: &Task) -> Result<()> {
    let new = vnab_kit::pic::new_files(&game.work)?;
    if new.is_empty() {
        anyhow::bail!("{}", vnab_kit::pic::nothing_new());
    }
    let mut by: BTreeMap<usize, Vec<(String, PathBuf)>> = BTreeMap::new();
    let mut bad = Vec::new();
    for (key, list) in new {
        match game.archive_by_key(&key) {
            Some(a) => by.entry(a).or_default().extend(list),
            None => bad.push(trf!("{key}：游戏里没有这个封包", "{key}: the game has no such archive")),
        }
    }
    let picked = game.pick(arcs)?;
    let mut todo: Vec<(usize, BTreeMap<usize, Vec<u8>>)> = Vec::new();
    for (a, list) in by.into_iter().filter(|(a, _)| picked.contains(a)) {
        task.check()?;
        let arc = game.archive(a)?;
        let mut changes = BTreeMap::new();
        for (member, path) in list {
            let Some(i) = arc.index.find(&member) else {
                bad.push(trf!("{}/{member}：不匹配任何成员", "{}/{member}: matches no member", stem(&arc.path)));
                continue;
            };
            let bytes = fsx::read(&path)?;
            if bytes != arc.read(i)? {
                changes.insert(i, bytes);
            }
        }
        todo.push((a, changes));
    }
    anyhow::ensure!(
        bad.is_empty(),
        "{}",
        if vnab_core::i18n::zh() {
            format!("{} 里有 {} 项不匹配，什么都没回封：{}", PIC_NEW.rel(), count(bad.len()), bad.join("；"))
        } else {
            format!(
                "{} has {} that {} nothing; nothing was packed: {}",
                PIC_NEW.rel(),
                items(bad.len(), "", "items"),
                log::verb(bad.len(), "matches", "match"),
                bad.join("; ")
            )
        }
    );
    let mut plans = Vec::with_capacity(todo.len());
    for (a, changes) in todo {
        let arc = game.archive(a)?;
        plans.push(out::plan(game, arc, "pic", changes)?);
    }
    let mut packs = Packs::default();
    for p in out::commit_all(game, plans, task)? {
        packs.add(Some(p));
    }
    packs.total(Cat::Import, task);
    task.summary()
}

fn gallery(game: &Game, render: bool, read: Option<Codepage>, task: &Task) -> Result<()> {
    let v = crate::viewer::Viewer::load(game, read)?;
    vnab_kit::gallery::run(&v, &game.work, &bases(game), render, |_| usize::MAX, task)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::game::tests::make;

    fn run_in(dir: &Path, args: &[&str]) {
        let mut v = vec!["-g".to_owned(), dir.display().to_string()];
        v.extend(args.iter().map(|s| (*s).to_owned()));
        run(&v, &Task::silent()).unwrap_or_else(|e| panic!("{args:?}: {e:#}"));
    }

    /// 每一项的命令都是命令行里真有的命令（两种语言都能解析），都有帮助。
    #[test]
    fn command_line() {
        let _ui = crate::UI_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        vnab_kit::cli::check(&TOOL, menu).unwrap();
    }

    #[test]
    fn help_goes_to_the_task() {
        let _ui = crate::UI_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        for args in [vec!["-h"], vec!["scr", "-h"], vec![], vec!["msg", "import", "--help"]] {
            let args: Vec<String> = args.into_iter().map(str::to_owned).collect();
            run(&args, &Task::silent()).unwrap();
        }
        assert!(run(&["pak".to_owned(), "nothing".to_owned()], &Task::silent()).is_err());
    }

    #[test]
    fn scripts_are_known_by_name() {
        assert!(is_script("ysbin\\yst00001.ybn") && is_script("YSBIN/yst_list.ybn") && is_script("ysbin\\yscfg.ybn"));
        assert!(!is_script("ysbin\\x.ybn") && !is_script("ysl.ybn"));
        let u = Undecoded::default();
        u.check("a", "{\\x82}x{\\x90}");
        u.check("b", "{\\x0A}");
        assert_eq!(*u.0.lock().unwrap(), [("a".to_owned(), 2)]);
    }

    /// 记下全部记录的 sink。
    #[derive(Default)]
    struct Keep(std::sync::Mutex<Vec<log::Record>>);

    struct ToKeep(std::sync::Arc<Keep>);

    impl vnab_core::task::Sink for ToKeep {
        fn record(&self, r: &log::Record) {
            self.0.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push(r.clone());
        }
    }

    fn records(dir: &Path, args: &[&str]) -> Vec<log::Record> {
        let keep = std::sync::Arc::new(Keep::default());
        let mut v = vec!["-g".to_owned(), dir.display().to_string()];
        v.extend(args.iter().map(|s| (*s).to_owned()));
        run(&v, &Task::new(ToKeep(keep.clone()))).unwrap_or_else(|e| panic!("{args:?}: {e:#}"));
        keep.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone()
    }

    fn groups(r: &[log::Record]) -> Vec<&Group> {
        r.iter().filter_map(|x| if let log::Record::Group(g) = x { Some(g) } else { None }).collect()
    }

    /// `info` 是键值块 + “读取”组 + 合计；`pak list` 的 update 列写它的 update 所在的封包名；没有 Rust 的调试输出。
    #[test]
    fn records_follow_the_console_rules() {
        let _ui = crate::UI_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let t = make("records");
        let info = records(&t.0, &["info"]);
        assert!(
            info.iter()
                .any(|r| matches!(r, log::Record::Pairs(p) if p.rows.iter().any(|x| x.key == tr!("加密", "Encryption") && x.value.contains("YSTB XOR 0x"))))
        );
        let read = groups(&info).into_iter().find(|g| g.head.cat == Cat::Read.name()).expect("读取组");
        let Some(log::Record::Table(table)) = read.body.first() else { panic!("{read:?}") };
        let col = table.columns.iter().position(|c| c.name == "update").expect("update 列");
        assert!(table.rows.iter().any(|r| r[col] == "1"), "{table:?}");
        assert!(info.iter().any(|r| matches!(r, log::Record::Line(l) if l.total)));
        let list = records(&t.0, &["pak", "list"]);
        let cg = groups(&list).into_iter().find(|g| g.head.text.starts_with("pac/cg.ypf")).expect("cg 组");
        let Some(log::Record::Table(table)) = cg.body.first() else { panic!("{cg:?}") };
        let col = table.columns.iter().position(|c| c.name == "update").expect("update 列");
        assert!(table.rows.iter().any(|r| r[0] == "cg\\bg\\room.png" && r[col] == "update1.ypf"), "{table:?}");
        for r in info.iter().chain(&list) {
            for (_, cat, text) in r.flatten() {
                assert!(!text.contains("Some(") && !text.contains("Middle") && !text.contains("Murmur ") && !text.contains("Zlib"), "{cat} {text}");
            }
        }
    }

    #[test]
    fn member_names_stay_inside() {
        let d = Path::new("x");
        assert_eq!(member_path(d, "cg\\a.png").unwrap(), d.join("cg").join("a.png"));
        for bad in
            ["", ".", "..", "a\\..\\b", "a//b", "c:x", "a*b", "a?b", "a\"b", "a<b", "a>b", "a|b", "a\x01b", "a.", "a ", "CON", "nul.txt", "COM1", "lpt9.png"]
        {
            assert!(member_path(d, bad).is_err(), "{bad}");
        }
    }

    /// 全部命令在一个小游戏上跑一遍：不改时什么都不回封，改了只换改过的；写回读工作稿（wk）。
    #[test]
    fn every_command_works() {
        let _ui = crate::UI_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let t = make("cmd");
        let d = &t.0;
        let w = d.join("workplace");
        let at = |dir: workplace::Dir| dir.under(&w);
        // 什么都没导出：写回报错（先导出）。
        let fail = |args: &[&str]| {
            let mut v = vec!["-g".to_owned(), d.display().to_string()];
            v.extend(args.iter().map(|s| (*s).to_owned()));
            run(&v, &Task::silent()).is_err()
        };
        assert!(fail(&["scr", "import"]) && fail(&["msg", "import"]) && fail(&["pic", "import"]) && fail(&["pic", "convert"]));
        for args in [
            &["info"][..],
            &["pak", "list"],
            &["pak", "extract", "--skip-audio"],
            &["scr", "export"],
            &["msg", "export"],
            &["pic", "export"],
            &["pic", "gallery"],
            &["cfg", "export"],
            &["cfg", "import"],
            &["pak", "pack"],
            &["scr", "import"],
            &["msg", "import"],
        ] {
            run_in(d, args);
        }
        assert!(!at(ARCHIVE_OUT).exists(), "没改就不回封");
        // 写回时 wk 里没有的从 txt 复制过去。
        assert!(at(Text::Scr.wk()).join("ysbin").is_dir() && at(Text::Data.wk()).join("ysbin").is_dir() && at(Text::Msg.wk()).join("ysbin").is_dir());
        // pic 下用户用的目录都建好了。
        assert!(at(workplace::PIC_FIX_PRE).is_dir() && at(workplace::PIC_FIX_DO).is_dir() && at(workplace::PIC_FIX_FINISH).is_dir());
        let unpack = at(ARCHIVE_UNPACK).join("cg");
        assert!(unpack.join("cg").join("bg").join("room.png").is_file() && !unpack.join("bgm").exists());
        run_in(d, &["pak", "extract", "cg", "--only", "bgm/m01.wav"]);
        assert!(unpack.join("bgm").join("m01.wav").is_file());
        let scr = at(Text::Scr.txt()).join("ysbin").join("ysbin");
        assert!(scr.join("data").join("scr").join("def.yst.txt").is_file() && scr.join("data").join("scr").join("scene.txt").is_file());
        // 按源文件路径选脚本；解包出来的还是引擎用的名字。
        run_in(d, &["pak", "extract", "ysbin", "--only", "data/scr/def.yst"]);
        assert!(at(ARCHIVE_UNPACK).join("ysbin").join("ysbin").join("yst00001.ybn").is_file());
        // 数据表在 data\txt。
        assert!(at(Text::Data.txt()).join("ysbin").join("ysbin").join("ysl.ybn.txt").is_file() && !scr.join("ysl.ybn.txt").exists());
        let png = at(PIC_PNG).join("cg").join("cg").join("st").join("L").join("ch_a").join("A_L_b_01_a.ycg.png");
        assert!(png.is_file());

        // 译文：改 wk 里的；txt 里的不算。写回成 GBK，多一行，标签表不变（标签在最前面）。
        let rel = Path::new("ysbin").join("ysbin").join("data").join("scr").join("scene.txt");
        let (m_txt, m) = (at(Text::Msg.txt()).join(&rel), at(Text::Msg.wk()).join(&rel));
        let text = std::fs::read_to_string(&m).unwrap();
        assert!(text.contains("◇name◇ユリナ") && text.contains("◇msg◇「おはよう\\nございます」"), "{text}");
        std::fs::write(&m_txt, text.replace("◆msg◆「おはよう\\nございます」", "◆msg◆「txt 里的不读」")).unwrap();
        std::fs::write(&m, text.replace("◆msg◆「おはよう\\nございます」", "◆msg◆「早\\n上\\n好」")).unwrap();
        run_in(d, &["msg", "import", "--encoding", "gbk"]);
        let out = Archive::open(&at(ARCHIVE_OUT).join("ysbin.ypf")).unwrap();
        let old = Archive::open(&d.join("pac").join("ysbin.ypf")).unwrap();
        let diff: Vec<String> = (0..9).filter(|&i| out.read(i).unwrap() != old.read(i).unwrap()).map(|i| out.entry(i).unwrap().path().to_owned()).collect();
        // 有正文的两个换成了 GBK；定义里看不出用途的字符串没改，标签没挪（在最前面），表没动。
        assert_eq!(diff.len(), 2, "{diff:?}");
        assert!(diff.iter().all(|n| n.contains("yst0000")));
        drop((out, old));
        // 重新导出只覆盖 txt，工作稿不动。
        run_in(d, &["msg", "export"]);
        assert!(std::fs::read_to_string(&m).unwrap().contains("早\\n上\\n好") && !std::fs::read_to_string(&m_txt).unwrap().contains("txt 里的不读"));

        // 图片：fix_finish 里放一张改过的 YCG，转回到 pic\new，再回封。
        let mut img = images::decode(&std::fs::read(&png).unwrap()).unwrap();
        img.rgba[0] ^= 0x55;
        let fin = at(workplace::PIC_FIX_FINISH).join("cg").join("cg").join("st").join("L").join("ch_a").join("A_L_b_01_a.ycg.png");
        fsx::write(&fin, &images::to_png(&img).unwrap()).unwrap();
        // 不匹配任何成员的：报错，pic\new 一张都不写。
        let stray = at(workplace::PIC_FIX_FINISH).join("cg").join("typo.png");
        fsx::write(&stray, b"x").unwrap();
        assert!(fail(&["pic", "convert"]));
        assert!(!at(PIC_NEW).join("cg").exists());
        std::fs::remove_file(&stray).unwrap();
        run_in(d, &["pic", "convert"]);
        let new = at(PIC_NEW).join("cg").join("cg").join("st").join("L").join("ch_a").join("A_L_b_01_a.ycg");
        assert_eq!(images::decode(&std::fs::read(&new).unwrap()).unwrap(), img);
        run_in(d, &["pic", "import", "cg"]);
        let out = Archive::open(&at(ARCHIVE_OUT).join("cg.ypf")).unwrap();
        assert_eq!(images::decode(&out.read(1).unwrap()).unwrap(), img);
        drop(out);
        // 预览、查看器显示 pic\new 里的图。
        let g = Game::open(Some(d.clone()), None).unwrap();
        let v = crate::viewer::Viewer::load(&g, None).unwrap();
        use vnab_core::engine::Gallery as _;
        let key = &v.index()[1].items[0].key.clone();
        let f = &v.render(key, "1", &Task::silent()).unwrap()[0];
        assert_eq!(f.pixels, img.rgba);
        drop((v, g));
        // 解包目录里改一个文件。
        std::fs::write(unpack.join("note.txt"), b"new").unwrap();
        run_in(d, &["pak", "pack", "cg"]);
        let out = Archive::open(&at(ARCHIVE_OUT).join("cg.ypf")).unwrap();
        assert_eq!(out.read(out.index.find("note.txt").unwrap()).unwrap(), b"new");
        // 图片的改动还在。
        assert_eq!(images::decode(&out.read(1).unwrap()).unwrap(), img);
        drop(out);
        // 有一个失败就不回封：译文坏了一份、pic\new 里的图不匹配成员、解包目录里多了不认识的文件。
        let before = std::fs::read(at(ARCHIVE_OUT).join("ysbin.ypf")).unwrap();
        std::fs::write(&m, text.replace("◇msg◇　地の文", "◇msg◇地")).unwrap();
        assert!(fail(&["msg", "import"]));
        std::fs::write(&m, "x").unwrap();
        assert!(fail(&["msg", "import"]));
        assert_eq!(std::fs::read(at(ARCHIVE_OUT).join("ysbin.ypf")).unwrap(), before);
        fsx::write(&at(PIC_NEW).join("cg").join("nothing.png"), b"x").unwrap();
        assert!(fail(&["pic", "import"]));
        std::fs::remove_file(at(PIC_NEW).join("cg").join("nothing.png")).unwrap();
        std::fs::write(unpack.join("stray.txt"), b"x").unwrap();
        assert!(fail(&["pak", "pack"]));
        std::fs::remove_file(unpack.join("stray.txt")).unwrap();
        // 读不了的文件（这里是目录占了名字）不当没改。
        std::fs::remove_file(unpack.join("note.txt")).unwrap();
        run_in(d, &["pak", "pack", "cg"]);
        std::fs::create_dir_all(unpack.join("note.txt").join("x")).unwrap();
        std::fs::write(unpack.join("note.txt").join("x").join("y"), b"").unwrap();
        assert!(fail(&["pak", "pack", "cg"]));
        // 产品名、编码写错了；--only / --under 零命中报错；非 PNG 改后缀转回报错。
        assert!(fail(&["--product", "nope", "scr", "export"]) && fail(&["scr", "export", "--encoding", "nope"]));
        assert!(fail(&["pak", "extract", "--only", "does_not_exist"]));
        assert!(fail(&["scr", "export", "--under", "no_such_dir"]));
        assert!(fail(&["msg", "export", "--only", "no_such_script"]));
        assert!(fail(&["pic", "export", "--under", "no_such_pic_dir"]));
        let old_png = images::to_png(&images::tests::picture()).unwrap();
        let mut fake_jpg = std::io::Cursor::new(Vec::new());
        image::RgbImage::new(3, 4).write_to(&mut fake_jpg, image::ImageFormat::Jpeg).unwrap();
        assert!(convert_one(&old_png, fake_jpg.into_inner(), "fake.png").is_err());
    }

    /// P0：GBK 游戏的 msg import 移动标签时，ysl.ybn 使用实际读取代码页（GBK）而非硬编码 cp932。
    #[test]
    fn msg_import_updates_gbk_labels_with_read_codepage() {
        let _ui = crate::UI_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let t = crate::samples::TempDir::new("gbk-msg");
        let pac = t.0.join("pac");
        let cmds = crate::tables::Commands { list: crate::tables::tests::commands() };
        // 标签名含 GBK 特有简体字（CP932 编不出），正文位于标签前以便加换行触发标签位移。
        let src = ".version 555\n.encoding gbk\n    1  WORD| 你好\nLABEL 简体标签\n    2  END\n";
        let a = crate::asm::assemble(src, &cmds).unwrap();
        let key = crate::script::key_of_product(b"gbk game");
        let labels = vec![crate::tables::Label { name: "简体标签".into(), instruction: 1, script: 1, if_depth: 0, loop_depth: 0 }];
        let vars = vec![crate::tables::Variable { id: 127, scope: 1, storage: Some(0), script: 0, ty: 3, dims: vec![256], init: Some("rpn[]".into()) }];
        let cfg = crate::tables::Config {
            width: 640,
            height: 480,
            image_order: [1, 0, 0, 0, 0, 0, 0, 0],
            sound_order: [1, 2, 0, 0],
            options: vec![0; 9],
            title: "测试".into(),
            ..Default::default()
        };
        let list = vec![crate::tables::ScriptFile { id: 1, path: "a.txt".into(), stamp: 0, fields: [0, 0], flags: Some(0) }];
        let t_build = |tbl: crate::tables::Table| tbl.build(Codepage::Gbk).unwrap();
        crate::assets::tests::pack(
            &pac.join("ysbin.ypf"),
            &[
                (
                    "ysbin\\ysc.ybn",
                    &t_build(crate::tables::Table::Commands {
                        version: 555,
                        reserved: 0,
                        commands: cmds.list.clone(),
                        messages: vec![String::new(); 37],
                        keys: vec![0; 256],
                    }),
                ),
                ("ysbin\\yst.ybn", &t_build(crate::tables::Table::Stats { version: 555, variables: 1000, texts: 1 })),
                ("ysbin\\ysl.ybn", &t_build(crate::tables::Table::Labels { version: 555, labels })),
                ("ysbin\\ysv.ybn", &t_build(crate::tables::Table::Variables { version: 555, variables: vars })),
                ("ysbin\\yscfg.ybn", &t_build(crate::tables::Table::Config { version: 555, config: cfg })),
                ("ysbin\\yst_list.ybn", &t_build(crate::tables::Table::Scripts { version: 555, scripts: list })),
                ("ysbin\\yst00001.ybn", &a.script.build(key).unwrap()),
            ],
        );
        std::fs::write(t.0.join("engine.dll"), crate::exe::tests::with_table(Codepage::Gbk)).unwrap();
        run_in(&t.0, &["msg", "export", "--encoding", "gbk"]);
        let rel = Path::new("ysbin").join("ysbin").join("a.txt");
        let txt = Text::Msg.txt().under(&t.0.join("workplace")).join(&rel);
        let wk = Text::Msg.wk().under(&t.0.join("workplace")).join(&rel);
        let content = std::fs::read_to_string(&txt).unwrap();
        // 译文插入 \n，把 1 条 WORD 扩成 3 条指令，驱动 LABEL 简体标签 从 1 移动到 3。
        fsx::write(&wk, content.replace("◆msg◆你好", "◆msg◆第一行\\n第二行").as_bytes()).unwrap();
        run_in(&t.0, &["msg", "import"]);
        let out = Archive::open(&ARCHIVE_OUT.under(&t.0.join("workplace")).join("ysbin.ypf")).unwrap();
        let ysl_bytes = out.read(out.index.find("ysbin\\ysl.ybn").unwrap()).unwrap();
        let crate::tables::Table::Labels { labels, .. } = crate::tables::Table::parse(&ysl_bytes, Codepage::Gbk).unwrap() else { panic!() };
        assert_eq!(labels[0].name, "简体标签");
        assert_eq!(labels[0].instruction, 3);
    }

    /// 多封包与多文件写回原子性：任一封包或文件失败时，先前校验通过的也不落盘。
    #[test]
    fn multi_target_imports_are_atomic() {
        let _ui = crate::UI_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let t = make("atomic");
        let d = &t.0;
        let w = d.join("workplace");
        let fail = |args: &[&str]| {
            let mut v = vec!["-g".to_owned(), d.display().to_string()];
            v.extend(args.iter().map(|s| (*s).to_owned()));
            run(&v, &Task::silent()).is_err()
        };
        // 1) pak pack：cg.ypf 合法改动，ysbin.ypf 放杂文件 -> cg.ypf 也不应落盘。
        run_in(d, &["pak", "extract"]);
        std::fs::write(ARCHIVE_UNPACK.under(&w).join("cg").join("note.txt"), b"changed").unwrap();
        std::fs::write(ARCHIVE_UNPACK.under(&w).join("ysbin").join("stray.bin"), b"bad").unwrap();
        assert!(fail(&["pak", "pack"]));
        assert!(!ARCHIVE_OUT.under(&w).join("cg.ypf").exists());
        // 2) cfg import：yscfg.dat 合法改动，yssfs.dat 文本写坏 -> yscfg.dat 也不应写出。
        std::fs::write(d.join("yscfg.dat"), [1u8; 128]).unwrap();
        std::fs::write(d.join("yssfs.dat"), [0u8; 128]).unwrap();
        run_in(d, &["cfg", "export"]);
        let cfg1 = Text::Cfg.txt().under(&w).join("yscfg.dat.toml");
        let cfg1_wk = Text::Cfg.wk().under(&w).join("yscfg.dat.toml");
        let cfg2_wk = Text::Cfg.wk().under(&w).join("yssfs.dat.toml");
        fsx::write(&cfg1_wk, std::fs::read_to_string(&cfg1).unwrap().replace("sse = 16843009", "sse = 0").as_bytes()).unwrap();
        fsx::write(&cfg2_wk, b"not valid toml = = =").unwrap();
        assert!(fail(&["cfg", "import"]));
        assert!(!CFG_OUT.under(&w).join("yscfg.dat").exists());
        // 3) save import：s1 合法改动，s2 文本写坏 -> s1 也不应写出。
        let sdir = d.join("save");
        std::fs::create_dir_all(&sdir).unwrap();
        let sv = crate::save::tests::sample(crate::ypf::Codec::Zlib, false).build().unwrap();
        std::fs::write(sdir.join("s1.sd"), &sv).unwrap();
        std::fs::write(sdir.join("s2.sd"), &sv).unwrap();
        run_in(d, &["save", "export"]);
        let s1_txt = Text::Save.txt().under(&w).join("s1").join("save.toml");
        let s1_wk = Text::Save.wk().under(&w).join("s1").join("save.toml");
        let s2_wk = Text::Save.wk().under(&w).join("s2").join("save.toml");
        fsx::write(&s1_wk, std::fs::read_to_string(&s1_txt).unwrap().replace("= 1.5", "= 9.5").as_bytes()).unwrap();
        fsx::write(&s2_wk, b"broken = 1\n").unwrap();
        assert!(fail(&["save", "import"]));
        assert!(!SAVE_OUT.under(&w).join("s1.sd").exists());
    }
}
