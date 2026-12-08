//! 命令行：`vnab krkr [-g 游戏目录] [-w 工作目录] [-j 线程数] <命令>`。
//! `-h` 是全部命令和参数（[`help::full`]，中英文跟界面语言）。
//!
//! | 命令 | 作用 | 输出（工作目录下） |
//! |---|---|---|
//! | `info` | 游戏概览：过滤器和密钥、各封包 | — |
//! | `pak list [封包…]` | 列成员 | — |
//! | `pak extract [封包…]` | 解包 | `archive\unpack\<封包>\` |
//! | `pak pack [封包…]` | 回封：解包目录里与原成员不同的文件换进去 | `archive\out\<封包>.xp3` |
//! | `scr export [封包…]` | 脚本、PSB、文本导出成可编辑文本 | `scr\txt\<封包>\<成员>.txt` |
//! | `scr source [封包…]` | TJS2 字节码反编译成 TJS 源码 | `scr\src\<封包>\<成员>` |
//! | `scr import [封包…]` | 工作稿 `scr\wk` 编回并回封 | `archive\out\` |
//! | `msg export [封包…]` | 翻译文本（◇◆ 双行）导出 | `msg\txt\<封包>\<成员>.txt` |
//! | `msg import [封包…]` | 工作稿 `msg\wk` 回注并回封 | `archive\out\` |
//! | `pic export [封包…]` | 图片导出 PNG；PSB 另出里面的图 | `pic\png\<封包>\<成员>.png`、`<成员>\` |
//! | `pic convert [--only 封包/成员]` | `pic\fix_finish` 里修好的 PNG 按原成员的格式转回 | `pic\new\<封包>\<成员>` |
//! | `pic import [封包…]` | 用 `pic\new` 里的图替换原成员并回封 | `archive\out\` |
//! | `pic layers <成员>` | 分层图（PIMG、图层表）列出图层 | — |
//! | `pic compose <成员> [--solo/--show/--hide 图层] [--layer 图层]` | 分层图按显隐导出整图、导出单层 | `pic\layers\<成员>\` |
//! | `pic gallery [--render]` | 图库清单 / 导出 | `gallery\{sprite,cg,other}\` |
//! | `pic viewer [--orig]` | 立绘查看器（图形界面） | — |
//! | `save export / import` | 存档导出成文本 / 工作稿 `save\wk` 压回 | `save\txt\<存档所在目录>\<存档>.txt` / `save\out\<存档所在目录>\<存档>` |
//! | `names recover / export / import` | Hxv4 封包的文件名 | `analysis\names.txt` |
//! | `l2d export / import / info / flow` | Live2D 模型：导出成 TOML、编回并回封、概览、信息流（[`vnab_kit::l2d`]） | `model\…`、`archive\out\` |
//!
//! 不写封包就是全部封包；这时有 update 的脚本不处理（引擎用的是 update 里的那一份）。
//! 文本类：导出写 `txt`（覆盖），写回读 `wk`（`wk` 里没有的先从 `txt` 复制，已有的不覆盖，见 [`vnab_core::workplace`]）。

pub mod help;
pub mod l2d;
mod msg;
mod names;
mod pic;
mod save;

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use rayon::prelude::*;
use vnab_core::Task;
use vnab_core::browse::words;
use vnab_core::encoding::Codepage;
use vnab_core::engine::{Ask, MenuEntry};
use vnab_core::log::{Cat, Group, Line, Table, count, items, size};
use vnab_core::workplace::{self, ANALYSIS_NAMES, ARCHIVE_OUT, ARCHIVE_UNPACK, Dir, PIC_LAYERS, PIC_NEW, PIC_PNG, SAVE_OUT, SCR_SRC, Text};
use vnab_kit::cli::{Common, InfoArchive, InfoArgs, InfoFact, InfoReport, Tool, read_encoding};

use crate::fsx;
use crate::game::{self, Game, ext_of};
use crate::ops;
use crate::tjs::decompile;
use crate::xp3::{self, Archive};

/// 这个引擎的命令行。
pub const TOOL: Tool = Tool {
    id: "krkr",
    parser: <Cli as clap::CommandFactory>::command,
    english: help::ENGLISH,
    game: (
        "游戏目录（里面或它的一层子目录里有 XP3 封包），游戏目录只读不写；默认当前目录",
        "Game directory (has XP3 archives in it or in its direct subdirectories); it is only read, never written; default: the current directory",
    ),
    encodings: (
        "编码：encoding_rs 的全部编码和 UTF-16LE/BE，写名字、别名、WHATWG 标签或 Windows 代码页号都行，如 cp932（= sjis、932）、gbk（= cp936、936）、gb18030、big5、cp949（= euc-kr）、utf-8（= 65001）、euc-jp、windows-1252、koi8-r、utf-16le；读取编码写 auto 是按内容判断。不写封包就是游戏里的全部封包（脚本、图片按内容认）",
        "Encodings: every encoding_rs encoding plus UTF-16LE/BE, by name, alias, WHATWG label or Windows code page number, e.g. cp932 (= sjis, 932), gbk (= cp936, 936), gb18030, big5, cp949 (= euc-kr), utf-8 (= 65001), euc-jp, windows-1252, koi8-r, utf-16le; auto as a read encoding detects it from content. Without archive names every archive of the game is used (scripts and images are recognized by content)",
    ),
};

#[derive(Parser)]
#[command(about = "vnab krkr —— KiriKiri 引擎资源工具（XP3 封包 / 脚本与 PSB / 翻译文本 / 图片 / 图库）")]
struct Cli {
    #[command(flatten)]
    common: Common,
    /// 封包的过滤器（游戏里找不到、或几种都匹配时）：plain、nekopara1、byte:<右移位数>、pair、rolling:<十六进制种子>:<周期>
    #[arg(long, global = true, value_name = "过滤器")]
    filter: Option<String>,
    /// 加密 PSB 的 32 位密钥：十进制，或带 0x 前缀的十六进制
    #[arg(long, global = true, value_name = "密钥")]
    psb_key: Option<String>,
    /// DataPack（.dat / 存档）的 AES-CBC 初始向量（明文或 hex:<十六进制>）
    #[arg(long, global = true, value_name = "向量")]
    datapack_iv: Option<String>,
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// 游戏概览：过滤器和密钥、各封包
    Info(InfoArgs),
    /// 封包（.xp3）：列成员、解包、回封
    #[command(subcommand)]
    Pak(PakCmd),
    /// 脚本（TJS2、KAG）、PSB 和文本：导出成可编辑文本、写回
    #[command(subcommand)]
    Scr(ScrCmd),
    /// 翻译文本（◇◆ 双行）：导出、回注
    #[command(subcommand)]
    Msg(msg::MsgCmd),
    /// 图片：导出 PNG、转回引擎格式、回封，图库清单，立绘查看器
    #[command(subcommand)]
    Pic(pic::PicCmd),
    /// 存档：导出成文本、写回
    #[command(subcommand)]
    Save(save::SaveCmd),
    /// Live2D 模型：导出成可改的 TOML、编回、概览、信息流
    #[command(subcommand)]
    L2d(vnab_kit::l2d::L2dCmd),
    /// Hxv4 封包的文件名（封包里只有哈希）：恢复、导出、导入名单
    #[command(subcommand)]
    Names(names::NamesCmd),
}

#[derive(Subcommand)]
enum PakCmd {
    /// 列成员
    List {
        /// 封包名（如 scn）或封包文件，可多个；默认全部
        arcs: Vec<String>,
    },
    /// 解包到 <工作目录>\archive\unpack\<封包>\
    Extract {
        /// 封包名或封包文件，可多个；默认全部
        arcs: Vec<String>,
        /// 不解声音（OGG / Opus / WAV）
        #[arg(long)]
        skip_audio: bool,
        /// 只处理这个成员（成员名，不分大小写；以 / 结尾的是文件夹，它下面的全部成员），可写多次；默认全部
        #[arg(long, value_name = "成员")]
        only: Vec<String>,
    },
    /// 回封：解包目录里与原成员不同的文件换进去，写到 <工作目录>\archive\out\
    Pack {
        /// 封包名或封包文件，可多个；默认解包目录里有的全部
        arcs: Vec<String>,
        /// 同步解包目录中的新增与删除文件（仅非 Hxv4 封包支持）
        #[arg(long)]
        sync: bool,
    },
    /// 从目录从零打包一个新的非 Hxv4 XP3 封包
    Build {
        /// 待打包的源目录
        #[arg(value_name = "目录")]
        dir: PathBuf,
        /// 输出的 .xp3 封包路径
        #[arg(value_name = "输出封包")]
        out: PathBuf,
    },
}

#[derive(Subcommand)]
enum ScrCmd {
    /// 脚本（TJS2 反汇编、KAG）、PSB 和文本导出成可编辑文本，写到 <工作目录>\scr\txt\<封包>\<成员>.txt
    Export {
        /// 封包名或封包文件，可多个；默认全部
        arcs: Vec<String>,
        /// 没有记号的文本的读取编码（auto 或任一编码名，如 cp932、gbk、utf-8、936），auto 是引擎自己的读取编码
        #[arg(long, value_name = "编码", default_value = "auto")]
        encoding: String,
        /// 只处理这个成员（成员名，不分大小写；以 / 结尾的是文件夹，它下面的全部成员），可写多次；默认全部
        #[arg(long, value_name = "成员")]
        only: Vec<String>,
    },
    /// TJS2 字节码反编译成 TJS 源码，写到 <工作目录>\scr\src\<封包>\<成员>
    Source {
        /// 封包名或封包文件，可多个；默认全部
        arcs: Vec<String>,
        /// 只处理这个成员（成员名，不分大小写；以 / 结尾的是文件夹，它下面的全部成员），可写多次；默认全部
        #[arg(long, value_name = "成员")]
        only: Vec<String>,
    },
    /// 将 <工作目录>\scr\src 里的 TJS 源码编译为 TJS2 字节码并回封到 <工作目录>\archive\out\
    Compile {
        /// 封包名或封包文件，可多个；默认全部
        arcs: Vec<String>,
        /// 只处理这个成员（成员名，不分大小写；以 / 结尾的是文件夹，它下面的全部成员），可写多次；默认全部
        #[arg(long, value_name = "成员")]
        only: Vec<String>,
    },
    /// 工作稿 <工作目录>\scr\wk 里的文本编回并回封到 <工作目录>\archive\out\（wk 里没有的先从 scr\txt 复制）
    Import {
        /// 封包名或封包文件，可多个；默认全部
        arcs: Vec<String>,
        /// 没有记号的原文本的读取编码，auto 是引擎自己的读取编码
        #[arg(long, value_name = "编码", default_value = "auto")]
        read: String,
        /// 写回编码，只用于本来不是 Unicode 的文本（默认和原来相同）
        #[arg(long, value_name = "编码")]
        encoding: Option<String>,
    },
}

/// 解析 `--psb-key` / 设置 `psb_key`：裸数字是十进制，`0x` 前缀或含 A-F 的旧写法是十六进制。
pub(crate) fn parse_psb_key(spec: &str) -> Result<u32> {
    let trimmed = spec.trim();
    let prefixed = trimmed.strip_prefix("0x").or_else(|| trimmed.strip_prefix("0X"));
    let radix = if prefixed.is_some() || trimmed.bytes().any(|b| matches!(b, b'a'..=b'f' | b'A'..=b'F')) { 16 } else { 10 };
    u32::from_str_radix(prefixed.unwrap_or(trimmed), radix).with_context(|| {
        trf!("PSB 密钥格式不对：{spec}（应为 32 位十进制数或带 0x 前缀的十六进制数）", "bad PSB key: {spec} (expected 32-bit decimal or 0x-prefixed hex)")
    })
}

/// 解析 `--datapack-iv` / 设置 `datapack_iv`（`hex:<十六进制>` 或原样 UTF-8 字节）。
pub(crate) fn parse_datapack_iv(spec: &str) -> Result<Vec<u8>> {
    let trimmed = spec.trim();
    if let Some(hex) = trimmed.strip_prefix("hex:").or_else(|| trimmed.strip_prefix("HEX:")) {
        let clean: Vec<u8> = hex.bytes().filter(|b| !b.is_ascii_whitespace()).collect();
        anyhow::ensure!(clean.len().is_multiple_of(2), "{}", trf!("DataPack IV 十六进制长度必须为偶数：{spec}", "DataPack IV hex length must be even: {spec}"));
        let mut out = Vec::with_capacity(clean.len() / 2);
        for pair in clean.as_chunks::<2>().0 {
            let s = std::str::from_utf8(pair).with_context(|| trf!("DataPack IV 含非法字符：{spec}", "DataPack IV has invalid characters: {spec}"))?;
            out.push(u8::from_str_radix(s, 16).with_context(|| trf!("DataPack IV 含非法十六进制：{spec}", "DataPack IV has invalid hex: {spec}"))?);
        }
        return Ok(out);
    }
    Ok(trimmed.as_bytes().to_vec())
}

/// 执行一个命令行（引擎 id 之后的参数）。
pub fn run(args: &[String], task: &Task) -> Result<()> {
    let Some(Cli { common, filter, psb_key, datapack_iv, cmd }) = TOOL.open::<Cli>(args, task)? else { return Ok(()) };
    let filter = filter.as_deref().map(crate::keys::Scheme::parse).transpose()?;
    if let Cmd::Pak(PakCmd::Build { dir, out }) = cmd {
        let scheme = filter.unwrap_or(crate::keys::Scheme::Plain);
        return common.run(|| pak_build(&dir, &out, &scheme, task));
    }
    let psb_key = psb_key.as_deref().map(parse_psb_key).transpose()?;
    let datapack_iv = datapack_iv.as_deref().map(parse_datapack_iv).transpose()?.unwrap_or_default();
    let opts = game::OpenOptions { filter, psb_key, datapack_iv };
    let game = Arc::new(Game::open_options(common.game.clone(), common.work.clone(), opts, task)?);
    // `info` 的概览里本来就列着。
    if !game.notes.is_empty() && !matches!(cmd, Cmd::Info(_)) {
        let notes = vnab_core::log::noun(game.notes.len(), "notes");
        task.warn_list(Cat::Note, trf!("打开游戏时有 {} 项要注意", "{} {notes} from opening the game", count(game.notes.len())), &game.notes);
    }
    common.run(|| dispatch(&game, cmd, task))
}

/// 在打开的游戏上执行一个命令。
fn dispatch(game: &Arc<Game>, cmd: Cmd, task: &Task) -> Result<()> {
    let write = |e: Option<String>| e.as_deref().map(Codepage::parse).transpose();
    match cmd {
        Cmd::Info(a) => info(game, &a, task),
        Cmd::Pak(PakCmd::List { arcs }) => pak_list(game, &arcs, task),
        Cmd::Pak(PakCmd::Extract { arcs, skip_audio, only }) => pak_extract(game, &arcs, skip_audio, &only, task),
        Cmd::Pak(PakCmd::Pack { arcs, sync }) => pak_pack(game, &arcs, sync, task),
        Cmd::Pak(PakCmd::Build { dir, out }) => pak_build(&dir, &out, &crate::keys::Scheme::Plain, task),
        Cmd::Scr(ScrCmd::Export { arcs, encoding, only }) => scr_export(game, &arcs, read_encoding(&encoding)?, &only, task),
        Cmd::Scr(ScrCmd::Source { arcs, only }) => scr_source(game, &arcs, &only, task),
        Cmd::Scr(ScrCmd::Compile { arcs, only }) => scr_compile(game, &arcs, &only, task),
        Cmd::Scr(ScrCmd::Import { arcs, read, encoding }) => scr_import(game, &arcs, read_encoding(&read)?, write(encoding)?, task),
        Cmd::Msg(cmd) => msg::run(game, cmd, task),
        Cmd::Pic(cmd) => pic::run(game, cmd, task),
        Cmd::Save(cmd) => save::run(game, cmd, task),
        Cmd::L2d(cmd) => l2d::run(game, cmd, task),
        Cmd::Names(cmd) => names::run(game, cmd, task),
    }
}

/// 菜单提问用的列表名：全部封包、带声音的封包。
pub const CHOICE_ARCHIVES: &str = "archives";
pub const CHOICE_AUDIO: &str = "audio";

fn is_audio(name: &str) -> bool {
    matches!(ext_of(name).as_str(), "ogg" | "opus" | "wav")
}

/// 菜单提问的选项：(参数值, 显示名)。
pub fn menu_choices(game: &Game, source: &str) -> Result<Vec<(String, String)>> {
    let item = |a: &Archive| (a.path.display().to_string(), game.rel(&a.path));
    match source {
        CHOICE_ARCHIVES => Ok(game.archives.iter().map(|a| item(a)).collect()),
        CHOICE_AUDIO => Ok(game.archives.iter().filter(|a| a.entries.iter().any(|e| is_audio(&e.name))).map(|a| item(a)).collect()),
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
    let (overview, archives, scripts, pictures) =
        (tr!("概览", "Overview"), tr!("封包", "Archives"), tr!("脚本与文本", "Scripts and text"), tr!("图片", "Images"));
    let saves = tr!("存档", "Saves");
    let models = tr!("Live2D 模型", "Live2D models");
    let repacked = tr!("只换改过的", "only changed ones are replaced");
    vec![
        item(overview, tr!("游戏信息", "Game info"), "", tr!("过滤器和密钥、各封包", "filters and keys, archives"), &["info"]),
        item(archives, tr!("查看封包内容", "List archive contents"), "", tr!("成员、大小；先选一个封包", "members, sizes; pick one archive"), &["pak", "list"])
            .ask(pick(false)),
        item(archives, tr!("解包封包", "Extract archives"), &ARCHIVE_UNPACK.rel(), tr!("可选封包", "pick archives"), &["pak", "extract"])
            .ask(pick(true))
            .ask(skip_audio),
        item(
            archives,
            tr!("回封解包目录", "Repack extracted directories"),
            &ARCHIVE_OUT.rel(),
            tr!("只换改过的成员", "only changed members are replaced"),
            &["pak", "pack"],
        ),
        item(archives, tr!("重新恢复文件名", "Recover file names again"), "", tr!("Hxv4 封包", "Hxv4 archives"), &["names", "recover"]),
        item(archives, tr!("导出文件名名单", "Export the name list"), &ANALYSIS_NAMES.rel(), tr!("Hxv4 封包", "Hxv4 archives"), &["names", "export"]),
        item(scripts, tr!("脚本、PSB、文本导出", "Export scripts, PSB and text"), &Text::Scr.txt().rel(), "", &["scr", "export"]),
        item(scripts, tr!("TJS2 反编译成源码", "Decompile TJS2 to source"), &SCR_SRC.rel(), "", &["scr", "source"]),
        item(scripts, tr!("工作稿编回并回封", "Build the working copy and repack"), &ARCHIVE_OUT.rel(), repacked, &["scr", "import"]),
        item(scripts, tr!("导出翻译文本", "Export translation text"), &Text::Msg.txt().rel(), tr!("◇◆ 双行", "◇◆ two-line"), &["msg", "export"]),
        item(scripts, tr!("译文回注并回封", "Inject translation and repack"), &ARCHIVE_OUT.rel(), repacked, &["msg", "import"]),
        item(pictures, tr!("图片导出 PNG", "Export images to PNG"), &PIC_PNG.rel(), "", &["pic", "export"]),
        item(pictures, words::convert_png(), &PIC_NEW.rel(), tr!("读 pic\\fix_finish", "reads pic\\fix_finish"), &["pic", "convert"]),
        item(pictures, words::import_png(), &ARCHIVE_OUT.rel(), repacked, &["pic", "import"]),
        item(
            pictures,
            tr!("图库清单", "Gallery list"),
            "",
            tr!("加 --render 导出到 gallery\\sprite、cg、other", "add --render to export to gallery\\sprite, cg, other"),
            &["pic", "gallery"],
        ),
        item(
            models,
            tr!("Live2D 导出成 TOML", "Export Live2D to TOML"),
            &Text::Model.txt().rel(),
            tr!("moc3、JSON；另有 model\\unpack、model\\flow", "moc3, JSON; also model\\unpack, model\\flow"),
            &["l2d", "export"],
        ),
        item(
            models,
            tr!("Live2D 工作稿编回并回封", "Build the Live2D working copy and repack"),
            &ARCHIVE_OUT.rel(),
            tr!("读 model\\wk；只换改过的", "reads model\\wk; only changed ones are replaced"),
            &["l2d", "import"],
        ),
        item(saves, tr!("存档解开", "Decode saves"), &Text::Save.txt().rel(), tr!("变量、缩略图", "variables, thumbnails"), &["save", "export"]),
        item(
            saves,
            tr!("工作稿压回存档", "Encode the working copies"),
            &SAVE_OUT.rel(),
            tr!("读 save\\wk，不动游戏目录", "reads save\\wk; game directory untouched"),
            &["save", "import"],
        ),
        item(
            pictures,
            tr!("立绘查看器", "Character viewer"),
            "",
            tr!("图形界面；pic\\new 里有汉化图时显示它", "GUI; shows the picture in pic\\new when there is one"),
            &["pic", "viewer"],
        ),
    ]
}

/// 紧凑计数表达：中文用 `13 封包` / `20 199 成员`，英文自动处理单复数 `1 archive` / `13 archives`。
pub use vnab_kit::cli::qty;

/// 引擎分析的一项：类别、标签、值、附注（空）、值的全文、是否为警告。
pub struct Fact {
    pub cat: Cat,
    pub key: String,
    pub value: String,
    pub note: String,
    pub full: String,
    pub warn: bool,
}

/// 引擎分析（`info` 和资源浏览器的控制台共用）：加密方案、Hxv4 索引与名称还原、来源及告警。
pub fn facts(game: &Game) -> Vec<Fact> {
    let mut out = Vec::new();
    let fact = |cat, key: &str, value: String| Fact { cat, key: key.to_owned(), value, note: String::new(), full: String::new(), warn: false };

    // 汇总有效加密方案：优先展示静态提取结果，再补充文件头推导 / --filter 命中的非明文方案，避免上下矛盾。
    let mut active: Vec<(&crate::keys::Scheme, String)> = Vec::new();
    for f in &game.found {
        active.push((&f.scheme, f.from.clone()));
    }
    for a in &game.archives {
        if let Some(s) = &a.scheme
            && !matches!(s, crate::keys::Scheme::Plain)
            && !active.iter().any(|(x, _)| x.same(s))
        {
            active.push((s, a.scheme_from.clone()));
        }
    }
    if active.is_empty() {
        if game.archives.iter().any(|a| matches!(a.scheme, Some(crate::keys::Scheme::Plain))) {
            out.push(fact(Cat::Key, tr!("加密", "Encryption"), tr!("无", "None").to_owned()));
        } else {
            out.push(Fact { warn: true, ..fact(Cat::Key, tr!("加密", "Encryption"), tr!("未知", "Unknown").to_owned()) });
        }
    } else {
        for (scheme, from) in active {
            out.push(fact(Cat::Key, tr!("加密", "Encryption"), scheme.detail()));
            if let Some(index) = scheme.hxv4_index() {
                out.push(fact(Cat::Key, tr!("索引", "Index"), index));
            }
            if !from.is_empty() {
                out.push(fact(Cat::Key, tr!("来源", "Source"), from));
            }
        }
    }
    if let Some(key) = game.psb_key {
        out.push(fact(Cat::Key, tr!("PSB 密钥", "PSB key"), format!("{key} (0x{key:08X})")));
    }
    if game.archives.iter().any(|a| a.is_hxv4()) {
        let ((kf, tf), (kd, td)) = game.names.tally(&game.archives);
        let value = trf!("文件 {}，目录 {}", "files {}, folders {}", vnab_core::log::ratio(kf, tf), vnab_core::log::ratio(kd, td));
        out.push(fact(Cat::Key, tr!("还原", "Recovered"), value));
    }
    for n in &game.notes {
        out.push(Fact { warn: true, ..fact(Cat::Note, tr!("警告", "Warning"), n.clone()) });
    }
    out
}

/// 构建封包汇总表；全无 update 时自动隐藏 `update` 列。返回 `(表格, 封包数, 成员数)`。
fn archives_table(game: &Game) -> (Table, usize, usize) {
    let mut rows: Vec<(String, usize, usize, u64, &'static str)> = Vec::with_capacity(game.archives.len());
    let mut total = 0;
    let mut any_update = false;
    for (i, a) in game.archives.iter().enumerate() {
        let real = a.entries.iter().filter(|e| !e.notice).count();
        let updated = (0..a.entries.len()).filter(|&k| !a.entries[k].notice && game.shadowed(i, k)).count();
        let bytes = std::fs::metadata(&a.path).map_or(0, |m| m.len());
        let scheme = a.scheme.as_ref().map_or_else(|| tr!("未知", "Unknown"), |s| s.name());
        any_update |= updated > 0;
        total += real;
        rows.push((game.shown(&a.path), real, updated, bytes, scheme));
    }
    let mut cols: Vec<&str> = vec![tr!("封包", "Archive"), tr!("成员>", "Members>")];
    if any_update {
        cols.push("update>");
    }
    cols.push(tr!("大小>", "Size>"));
    cols.push(tr!("加密", "Encryption"));
    let mut table = Table::new(&cols);
    for (path, real, updated, bytes, scheme) in rows {
        let mut r = vec![path, count(real)];
        if any_update {
            r.push(count(updated));
        }
        r.push(size(bytes));
        r.push(scheme.to_owned());
        table.row(r);
    }
    (table, game.archives.len(), total)
}

/// 资源浏览器打开游戏时写的分析：含顶栏徽章、悬停技术卡片、精简键值对与对齐封包表。
pub fn analysis(game: &Game) -> Vec<(String, String)> {
    use vnab_core::log::overview;

    let mut out = Vec::new();
    let variant = game.variant_name();
    let (enc_badge, enc_short, warn) = game.encryption_summary();
    let badge = match enc_badge {
        Some(e) => format!("{variant} · {e}"),
        None => variant.to_owned(),
    };
    let (table, n_arc, total_members) = archives_table(game);
    let summary = format!("{enc_short} · {}", qty(n_arc, "封包", "archives"));
    let fact_list = facts(game);

    // 顶栏引擎徽章悬停卡片：精简紧凑的技术摘要（不复读路径、不展开超长 64 位索引）。
    let mut tip_lines = vec![badge.clone()];
    for f in &fact_list {
        if f.key == tr!("加密", "Encryption") || f.key == tr!("来源", "Source") {
            tip_lines.push(trf!("{}：{}", "{}: {}", f.key, f.value));
        }
    }
    tip_lines.push(trf!("封包：{} · {}", "Archives: {} · {}", qty(n_arc, "封包", "archives"), qty(total_members, "成员", "members")));
    for f in &fact_list {
        if f.key == tr!("还原", "Recovered") {
            tip_lines.push(trf!("{}：{}", "{}: {}", f.key, f.value));
        }
    }
    if let Some(first_warn) = fact_list.iter().find(|f| f.warn) {
        tip_lines.push(trf!("{}：{}", "{}: {}", first_warn.key, first_warn.value));
    }

    overview::push_badge(&mut out, badge);
    overview::push_title(&mut out, variant);
    overview::push_summary(&mut out, summary);
    if warn {
        overview::push_warn_level(&mut out);
    }
    overview::push_tip(&mut out, tip_lines.join("\n"));

    for f in fact_list {
        if f.warn {
            overview::push_warn_pair(&mut out, f.key, f.value);
        } else {
            overview::push_pair(&mut out, f.key, f.value);
        }
    }
    overview::push_table(&mut out, &table);
    out
}

fn info(game: &Game, args: &InfoArgs, task: &Task) -> Result<()> {
    let mut report = InfoReport {
        engine: "krkr".to_owned(),
        title: game::file_name(&game.root),
        game_dir: game.root.clone(),
        work_dir: game.work.clone(),
        ..InfoReport::default()
    };
    for f in facts(game) {
        report.facts.push(InfoFact::new(f.key, f.value).note(f.note).full(f.full).warn(f.warn));
    }
    for (i, a) in game.archives.iter().enumerate() {
        let real = a.entries.iter().filter(|e| !e.notice).count();
        let updated = (0..a.entries.len()).filter(|&k| !a.entries[k].notice && game.shadowed(i, k)).count();
        let bytes = std::fs::metadata(&a.path).map_or(0, |m| m.len());
        let scheme = a.scheme.as_ref().map_or_else(|| tr!("未知", "Unknown"), |s| s.name());
        let mut extra = BTreeMap::new();
        if let Some(s) = &a.scheme {
            let detail = s.detail();
            if detail != s.name() {
                extra.insert("scheme_detail".to_owned(), detail);
            }
            if let Some(index) = s.hxv4_index() {
                extra.insert("hxv4_index".to_owned(), index);
            }
        }
        if !a.scheme_from.is_empty() {
            extra.insert("scheme_from".to_owned(), a.scheme_from.clone());
        }
        if let Some(m) = game.mounted_at(i) {
            extra.insert("mounted_at".to_owned(), m.to_string());
        }
        if !a.problems.is_empty() {
            extra.insert("problems".to_owned(), a.problems.join("；"));
        }
        report.archives.push(InfoArchive { path: game.shown(&a.path), members: real, updated, size: bytes, encryption: scheme.to_owned(), extra });
    }
    report.emit(args, task)
}

fn pak_list(game: &Game, arcs: &[String], task: &Task) -> Result<()> {
    let (mut archives, mut total) = (0, 0);
    for a in game.pick(arcs)? {
        task.check()?;
        let arc = game.archive(a)?;
        let mut table = Table::new(&[tr!("成员", "Member"), tr!("大小>", "Size>"), "update"]);
        let mut n = 0;
        for (i, e) in arc.entries.iter().enumerate().filter(|(_, e)| !e.notice) {
            table.row([e.name.clone(), size(e.size), game.update(a, i).unwrap_or_default()]);
            n += 1;
        }
        let head = Line::info(Cat::List, game.shown(&arc.path)).value(qty(n, "成员", "members")).full_path(&arc.path);
        task.put(Group::new(head).all().open().with(table));
        archives += 1;
        total += n;
    }
    task.total(Line::ok(Cat::List, trf!("{} · {}", "{} · {}", qty(archives, "封包", "archives"), qty(total, "成员", "members"))));
    Ok(())
}

/// 封包里能处理的成员：不算警告文字；同名的只算最后一个（引擎用的也是它）。
/// `live`：有 update 的也不算，同时按虚拟路径匹配 `--only`（解决 VFS 目录右键导出漏掉自动路径 `update` 成员）。
/// `only` 里写的不存在的成员由 [`check_only`] 报错。
fn members(game: &Game, a: usize, only: &[String], live: bool) -> Result<Vec<usize>> {
    let arc = game.archive(a)?;
    let mut last: BTreeMap<String, usize> = BTreeMap::new();
    for (i, e) in arc.entries.iter().enumerate().filter(|(_, e)| !e.notice) {
        let name = xp3::normal(&e.name);
        if only.is_empty() || only.iter().any(|o| matches_only(game, a, i, e, o, live)) {
            last.insert(name, i);
        }
    }
    let mut out: Vec<usize> = last.into_values().filter(|&i| !live || !game.shadowed(a, i)).collect();
    out.sort_unstable();
    Ok(out)
}

/// 不写封包时只处理生效的成员（有 update 的不算）；`--only` 写了具体成员的照写的来（文件夹不算）。
pub(super) fn live(arcs: &[String], only: &[String]) -> bool {
    arcs.is_empty() && only.iter().all(|o| o.ends_with(['/', '\\']))
}

/// `--only` 的一项要不要这个成员：成员名（不分大小写），或以 `/` 结尾的文件夹（它下面的全部成员）。
fn wanted(only: &str, name: &str) -> bool {
    let (o, n) = (xp3::normal(only), xp3::normal(name));
    if o.ends_with('/') { n.starts_with(&o) } else { n == o }
}

/// `--only` 匹配：按封包内成员名、`raw_name`，在 `live` 模式下也按虚拟路径（含自动路径 `update` 后的位置）匹配。
fn matches_only(game: &Game, a: usize, i: usize, e: &xp3::Entry, only: &str, live: bool) -> bool {
    wanted(only, &e.name) || wanted(only, &e.raw_name) || (live && game.vfs_display_path(a, i).is_some_and(|vp| wanted(only, &vp)))
}

/// `--only` 写的成员、文件夹在要处理的封包里一个都没有：报错（不要静默处理 0 个）。
pub(super) fn check_only(game: &Game, picked: &[usize], only: &[String], live: bool) -> Result<()> {
    for o in only {
        let found = picked
            .iter()
            .filter_map(|&a| game.archives.get(a).map(|arc| (a, arc)))
            .any(|(a, arc)| arc.entries.iter().enumerate().any(|(i, e)| !e.notice && (!live || !game.shadowed(a, i)) && matches_only(game, a, i, e, o, live)));
        anyhow::ensure!(found, "{}", trf!("要处理的封包里没有成员 {o}", "no member {o} in the archives to process"));
    }
    Ok(())
}

/// Windows 的设备名：不能当文件名（不分大小写，带不带扩展名都不行）。
fn reserved(part: &str) -> bool {
    let stem = part.split('.').next().unwrap_or(part).to_ascii_uppercase();
    matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || (stem.len() == 4 && (stem.starts_with("COM") || stem.starts_with("LPT")) && stem.as_bytes().get(3).is_some_and(|c| (b'1'..=b'9').contains(c)))
}

/// 成员名 → `dir` 下的路径。不能当文件名的字符、`%` 本身、设备名的头一个字写成 `%XX`（一一对应，可以还原）；名字里有 `..` 的出错。
/// Windows 不分大小写：同一批成员的路径撞了由 [`unique_paths`] 报错。
pub fn member_path(dir: &Path, name: &str) -> Result<PathBuf> {
    let mut p = dir.to_path_buf();
    let mut any = false;
    for part in name.split(['\\', '/']).filter(|s| !s.is_empty() && *s != ".") {
        anyhow::ensure!(part != "..", "{}", trf!("成员名 {name} 不能当文件名", "member name {name} cannot be used as a file name"));
        let last = part.chars().count() - 1;
        let device = reserved(part);
        let mut safe = String::with_capacity(part.len());
        for (i, c) in part.chars().enumerate() {
            if matches!(c, '%' | ':' | '*' | '?' | '"' | '<' | '>' | '|' | '\0'..='\x1F') || (i == last && matches!(c, '.' | ' ')) || (i == 0 && device) {
                safe.push_str(&format!("%{:02X}", c as u32));
            } else {
                safe.push(c);
            }
        }
        p.push(safe);
        any = true;
    }
    anyhow::ensure!(any, "{}", trf!("成员名 {name} 不能当文件名", "member name {name} cannot be used as a file name"));
    Ok(p)
}

/// 成员名经 [`member_path`] 转义后的 `/` 分隔相对路径（普通名字不变，保留名/非法字符转成 `%XX`）。
pub fn member_rel(name: &str) -> Result<String> {
    let p = member_path(Path::new(""), name)?;
    Ok(p.components().map(|c| c.as_os_str().to_string_lossy().into_owned()).collect::<Vec<_>>().join("/"))
}

/// 一批路径（不分大小写）不能撞：撞了报错，列出是哪些成员。
pub fn unique_paths<'a>(list: impl IntoIterator<Item = (&'a str, &'a Path)>) -> Result<()> {
    let mut seen: BTreeMap<String, &str> = BTreeMap::new();
    let mut clash = Vec::new();
    for (name, p) in list {
        let key = p.to_string_lossy().to_lowercase();
        if let Some(other) = seen.insert(key, name) {
            clash.push(format!("{other} / {name}"));
        }
    }
    anyhow::ensure!(
        clash.is_empty(),
        "{}",
        trf!("这些成员写到同一个文件（Windows 不分大小写）：{}", "these members map to the same file (Windows ignores case): {}", clash.join("；"))
    );
    Ok(())
}

/// 一个封包在工作目录某一类输出里的目录：`<dir>\<封包>`。
pub fn out_dir(game: &Game, dir: Dir, arc: &Archive) -> PathBuf {
    dir.under(&game.work).join(game.sub(arc))
}

/// 一张分层图（PIMG、图层表）按显隐导出的整图、单层的文件夹：`<工作目录>\pic\layers\<成员>\`（只供查看）。
pub fn layers_dir(game: &Game, name: &str) -> Result<PathBuf> {
    member_path(&PIC_LAYERS.under(&game.work), name)
}

/// 过滤器不明的封包解不出内容：报错（记在这一项上，命令最后返回失败），不处理它。
fn readable(arc: &Archive, task: &Task) -> Result<bool> {
    if arc.scheme.is_some() {
        return Ok(true);
    }
    let why = if arc.problems.is_empty() { tr!("过滤器不明", "unknown filter").to_owned() } else { arc.problems.join("；") };
    task.item_failed(arc.name(), &anyhow::anyhow!("{why}"))?;
    Ok(false)
}

/// 封包在控制台里的名字：相对游戏目录、去掉扩展名（`data`、`sub/patch2`）。
pub fn label(game: &Game, arc: &Archive) -> String {
    game.sub(arc).components().map(|c| c.as_os_str().to_string_lossy().into_owned()).collect::<Vec<_>>().join("/")
}

/// 结束一个封包的一段：做出了东西写结果行（`data → scr/txt/data`，值是计数），一个都没有只结束这一段。
pub fn end_archive(game: &Game, arc: &Archive, task: &Task, cat: Cat, dir: &Path, n: usize, noun: (&str, &str)) {
    if n == 0 {
        task.end_quiet();
    } else {
        task.end(Line::ok(cat, label(game, arc)).to(dir, &game.bases()).value(qty(n, noun.0, noun.1)));
    }
}

/// 命令的合计行：有失败时不写（失败由 [`Task::summary`] 报）。
pub fn put_total(task: &Task, line: Line) {
    if task.errors().is_empty() {
        task.total(line);
    }
}

/// `N 封包 · M 名词`。
pub fn archives_and(arcs: usize, n: usize, noun: (&str, &str)) -> String {
    trf!("{} · {}", "{} · {}", qty(arcs, "封包", "archives"), qty(n, noun.0, noun.1))
}

/// 成员（解包出来的）。
pub const MEMBERS: (&str, &str) = ("成员", "members");
/// 脚本（反编译出来的源码）。
pub const SCRIPTS: (&str, &str) = ("脚本", "scripts");
/// 文件（导出的文本、图）。
pub const FILES: (&str, &str) = ("文件", "files");

fn pak_extract(game: &Game, arcs: &[String], skip_audio: bool, only: &[String], task: &Task) -> Result<()> {
    let (mut archives, mut total) = (0, 0);
    let picked = game.pick(arcs)?;
    check_only(game, &picked, only, false)?;
    for a in picked {
        task.check()?;
        let arc = game.archive(a)?;
        let mut picked = members(game, a, only, false)?;
        picked.retain(|&i| !(skip_audio && arc.entries.get(i).is_some_and(|e| is_audio(&e.name))));
        if picked.is_empty() || !readable(arc, task)? {
            continue;
        }
        let dir = out_dir(game, ARCHIVE_UNPACK, arc);
        let paths: Vec<(String, PathBuf)> =
            picked.iter().map(|&i| Ok((arc.entry(i)?.name.clone(), member_path(&dir, &arc.entry(i)?.name)?))).collect::<Result<_>>()?;
        if let Err(e) = unique_paths(paths.iter().map(|(n, p)| (n.as_str(), p.as_path()))) {
            task.item_failed(arc.name(), &e)?;
            continue;
        }
        task.stage(&arc.name(), picked.len() as u64);
        let done: Vec<bool> = picked
            .into_par_iter()
            .map(|i| {
                let name = arc.entry(i).map(|e| e.name.clone()).unwrap_or_default();
                // 读的时候已经用 Adler-32 核对过。
                let r = task.each(&name, || fsx::write(&member_path(&dir, &name)?, &arc.read(i)?));
                task.advance(1);
                r.map(|v| v.is_some())
            })
            .collect::<Result<_, _>>()?;
        let ok = done.iter().filter(|d| **d).count();
        end_archive(game, arc, task, Cat::Unpack, &dir, ok, MEMBERS);
        archives += usize::from(ok > 0);
        total += ok;
    }
    put_total(task, Line::ok(Cat::Unpack, archives_and(archives, total, MEMBERS)));
    task.summary()
}

/// 要换的成员：(序号, 新内容)。
type Change = (usize, Vec<u8>);

/// 回封出来的封包放在哪。
pub fn out_archive(game: &Game, arc: &Archive) -> PathBuf {
    ARCHIVE_OUT.under(&game.work).join(game.rel(&arc.path))
}

/// 单个封包的待执行变更（替换、新增、删除成员）。
#[derive(Default)]
pub(crate) struct ArchiveOps {
    pub changes: BTreeMap<usize, Vec<u8>>,
    pub add: Vec<(String, Vec<u8>)>,
    pub remove: BTreeSet<usize>,
}

impl ArchiveOps {
    pub fn is_empty(&self) -> bool {
        self.changes.is_empty() && self.add.is_empty() && self.remove.is_empty()
    }

    pub fn count(&self) -> usize {
        self.changes.len() + self.add.len() + self.remove.len()
    }
}

/// 把 `changes` 增量换进封包，写到 `archive\out\`；没有改动就跳过。结束这一段进度，返回写没写。
pub fn repack(game: &Game, arc: &Archive, changes: BTreeMap<usize, Vec<u8>>, task: &Task) -> Result<bool> {
    if changes.is_empty() {
        task.end_quiet();
        task.info(Cat::Skip, trf!("{} 无变更", "{} unchanged", game.shown(&arc.path)));
        return Ok(false);
    }
    let Some(a) = game.index_of(&arc.path) else {
        let out = out_archive(game, arc);
        if let Err(e) = arc.repack(&changes, &out) {
            task.end_quiet();
            return Err(e);
        }
        let line = Line::ok(Cat::Pack, game.shown(&arc.path)).to(&out, &game.bases());
        task.end(line.value(trf!("更新 {}", "{} updated", qty(changes.len(), "成员", "members"))));
        return Ok(true);
    };
    let n = changes.len();
    task.end_quiet();
    let done = repack_all(game, vec![(a, changes)], task)?;
    Ok(done.archives > 0 && n > 0)
}

/// 读一个改过的文件：只有“不存在”算没有，别的读错报错。
pub fn read_changed(p: &Path) -> Result<Option<Vec<u8>>> {
    match std::fs::read(p) {
        Ok(b) => Ok(Some(b)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(anyhow::Error::new(e).context(trf!("无法读取 {}", "cannot read {}", p.display()))),
    }
}

/// 目录下的全部文件（递归）。
fn walk(dir: &Path, out: &mut Vec<PathBuf>) -> Result<()> {
    for e in std::fs::read_dir(dir).with_context(|| trf!("无法读取 {}", "cannot read {}", dir.display()))? {
        let p = e?.path();
        if std::fs::metadata(&p)?.is_dir() { walk(&p, out)? } else { out.push(p) }
    }
    Ok(())
}

/// 回封的结果：写了几个封包、换了几个成员。
#[derive(Debug, Clone, Copy, Default)]
pub struct Rebuilt {
    pub archives: usize,
    pub members: usize,
}

impl Rebuilt {
    /// 命令的合计行（`cat`：本命令的类别；正文不再重复左侧类别词）。
    pub fn total(self, task: &Task, cat: Cat) {
        let text = trf!("{}，更新 {}", "{}, {} updated", qty(self.archives, "封包", "archives"), qty(self.members, "成员", "members"));
        put_total(task, Line::ok(cat, text));
    }
}

/// 失败中止写入的统一短句。
pub(super) fn write_aborted(failed: usize) -> String {
    trf!("{} 项失败，已中止写入", "{} failed; write aborted", count(failed))
}

/// 多封包增量原子回封：支持替换 / 新增 / 删除成员，并在已有合法 `archive\out\<封包>` 上增量累积
/// （经 [`vnab_kit::incremental`] 自动比对原始封包戳记，源封包变化时自动回退原始封包重建）；
/// 所有封包先在临时文件中就绪，0 失败再统一换名落盘，并释放基础封包内存映射以兼容 Windows 文件锁。
pub(crate) fn repack_all_ops(game: &Game, plans: Vec<(usize, ArchiveOps)>, task: &Task) -> Result<Rebuilt> {
    repack_all_ops_inner(game, plans, true, task)
}

/// 静默回封版本（供 GUI 单项操作使用，避免与外层返回值重复输出两条结果行）。
pub(crate) fn repack_all_ops_quiet(game: &Game, plans: Vec<(usize, ArchiveOps)>, task: &Task) -> Result<Rebuilt> {
    repack_all_ops_inner(game, plans, false, task)
}

fn repack_all_ops_inner(game: &Game, plans: Vec<(usize, ArchiveOps)>, emit_lines: bool, task: &Task) -> Result<Rebuilt> {
    let mut done = Rebuilt::default();
    if !task.errors().is_empty() {
        return Ok(done);
    }
    let mut staged: Vec<(usize, PathBuf, PathBuf, usize)> = Vec::new();
    let cleanup = |staged: &[(usize, PathBuf, PathBuf, usize)]| {
        for (_, tmp, _, _) in staged {
            let _ = std::fs::remove_file(tmp);
        }
    };
    for (a, ops) in plans {
        if let Err(e) = task.check() {
            cleanup(&staged);
            return Err(e.into());
        }
        let orig_arc = game.archive(a)?;
        if ops.is_empty() {
            if emit_lines {
                task.info(Cat::Skip, trf!("{} 无变更", "{} unchanged", game.shown(&orig_arc.path)));
            }
            continue;
        }
        let out = out_archive(game, orig_arc);
        let op_count = ops.count();
        task.stage(&orig_arc.name(), 0);
        let staged_res: Result<PathBuf> = (|| {
            let base_path =
                vnab_kit::incremental::base_archive(&orig_arc.path, &out, |p| Ok(Archive::open(p, &game.filters).is_ok_and(|b| b.scheme.is_some())))?;
            if base_path == orig_arc.path {
                orig_arc.repack_staged_with_ops(&ops.changes, &ops.add, &ops.remove, &out)
            } else {
                // 在已有输出封包上增量叠加，把原封包成员索引按成员名映射到当前输出封包，并在返回前显式 drop 映射句柄。
                let mut base_arc = Archive::open(&base_path, &game.filters)?;
                base_arc.rename(&game.names);
                let mut mapped_changes: BTreeMap<usize, Vec<u8>> = BTreeMap::new();
                let mut mapped_add: Vec<(String, Vec<u8>)> = Vec::new();
                let mut mapped_remove: BTreeSet<usize> = BTreeSet::new();
                for (orig_idx, bytes) in ops.changes {
                    let e = orig_arc.entry(orig_idx)?;
                    if let Some(bi) = base_arc.find(&e.name).or_else(|| base_arc.find(&e.raw_name)) {
                        mapped_changes.insert(bi, bytes);
                    } else {
                        mapped_add.push((e.name.clone(), bytes));
                    }
                }
                for orig_idx in ops.remove {
                    let e = orig_arc.entry(orig_idx)?;
                    if let Some(bi) = base_arc.find(&e.name).or_else(|| base_arc.find(&e.raw_name)) {
                        mapped_remove.insert(bi);
                    }
                }
                for (name, bytes) in ops.add {
                    if let Some(bi) = base_arc.find(&name) {
                        mapped_remove.remove(&bi);
                        mapped_changes.insert(bi, bytes);
                    } else {
                        mapped_add.push((name, bytes));
                    }
                }
                let tmp = base_arc.repack_staged_with_ops(&mapped_changes, &mapped_add, &mapped_remove, &out)?;
                drop(base_arc);
                Ok(tmp)
            }
        })();
        match staged_res {
            Ok(tmp) => {
                task.end_quiet();
                staged.push((a, tmp, out, op_count));
            }
            Err(e) => {
                task.end_quiet();
                cleanup(&staged);
                task.item_failed(orig_arc.name(), &e)?;
                task.put(Line::error(Cat::Pack, write_aborted(task.errors().len())).value(game.shown(&orig_arc.path)));
                return Ok(Rebuilt::default());
            }
        }
    }
    for (idx, (a, tmp, out, n)) in staged.iter().enumerate() {
        let arc = game.archive(*a)?;
        if let Err(e) = std::fs::rename(tmp, out).with_context(|| trf!("无法写入 {}", "cannot write {}", out.display())) {
            cleanup(&staged[idx..]);
            task.item_failed(arc.name(), &e)?;
            return Ok(done);
        }
        if let Err(e) = vnab_kit::incremental::record_base_stamp(&arc.path, out) {
            task.item_failed(arc.name(), &e)?;
            return Ok(done);
        }
        if emit_lines {
            let line = Line::ok(Cat::Pack, game.shown(&arc.path)).to(out, &game.bases());
            task.put(line.value(trf!("更新 {}", "{} updated", qty(*n, "成员", "members"))));
        }
        done.archives += 1;
        done.members += *n;
    }
    Ok(done)
}

/// 多封包增量原子回封（仅替换成员的快捷入口）。
pub(super) fn repack_all(game: &Game, plans: Vec<(usize, BTreeMap<usize, Vec<u8>>)>, task: &Task) -> Result<Rebuilt> {
    let ops = plans.into_iter().map(|(a, changes)| (a, ArchiveOps { changes, ..ArchiveOps::default() })).collect();
    repack_all_ops_inner(game, ops, true, task)
}

fn repack_all_quiet(game: &Game, plans: Vec<(usize, BTreeMap<usize, Vec<u8>>)>, task: &Task) -> Result<Rebuilt> {
    let ops = plans.into_iter().map(|(a, changes)| (a, ArchiveOps { changes, ..ArchiveOps::default() })).collect();
    repack_all_ops_inner(game, ops, false, task)
}

/// 核查 `base` 顶层（以及多级封包路径的中间目录）是否存在不匹配任何封包的未知目录或杂文件。
fn check_unknown_dirs(game: &Game, base: &Path) -> Result<()> {
    match std::fs::metadata(base) {
        Ok(m) if m.is_dir() => {}
        Ok(_) => anyhow::bail!("{}", trf!("{} 不是目录", "{} is not a directory", base.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(anyhow::Error::new(e).context(trf!("无法读取 {}", "cannot read {}", base.display()))),
    }
    let norm = |p: &Path| p.to_string_lossy().to_lowercase();
    let mut arc_dirs = HashSet::new();
    let mut parents = HashSet::new();
    for arc in &game.archives {
        let d = base.join(game.sub(arc));
        arc_dirs.insert(norm(&d));
        let mut cur = d.as_path();
        while let Some(p) = cur.parent() {
            if p == base {
                break;
            }
            parents.insert(norm(p));
            cur = p;
        }
    }
    fn scan(dir: &Path, arc_dirs: &HashSet<String>, parents: &HashSet<String>, norm: &impl Fn(&Path) -> String, stray: &mut Vec<PathBuf>) -> Result<()> {
        for e in std::fs::read_dir(dir).with_context(|| trf!("无法读取 {}", "cannot read {}", dir.display()))? {
            let p = e?.path();
            let key = norm(&p);
            if std::fs::metadata(&p)?.is_dir() {
                if arc_dirs.contains(&key) {
                    continue;
                }
                if parents.contains(&key) {
                    scan(&p, arc_dirs, parents, norm, stray)?;
                } else {
                    stray.push(p);
                }
            } else {
                stray.push(p);
            }
        }
        Ok(())
    }
    let mut stray = Vec::new();
    scan(base, &arc_dirs, &parents, &norm, &mut stray)?;
    stray.sort();
    anyhow::ensure!(
        stray.is_empty(),
        "{}",
        trf!(
            "{} 里有 {} 不匹配任何封包，不回封：{}",
            "{} has {} matching no archive; not repacked: {}",
            vnab_core::log::path(base, &game.bases()),
            items(stray.len(), "项", "items"),
            stray.iter().take(10).map(|p| vnab_core::log::path(p, &game.bases())).collect::<Vec<_>>().join(tr!("，", ", "))
        )
    );
    Ok(())
}

/// 回封前准备工作稿：不指定封包时复制整个 `txt` 目录；指定封包时只复制选中封包的子目录，不顺带复制其余封包。
pub(super) fn prepare_wk(game: &Game, arcs: &[String], kind: Text, task: &Task) -> Result<PathBuf> {
    if arcs.is_empty() {
        return workplace::wk_dir(&game.work, kind, Path::new(""), task);
    }
    let picked = game.pick(arcs)?;
    let mut seen = HashSet::new();
    let mut any = false;
    let mut first_missing = None;
    for a in picked {
        if !seen.insert(a) {
            continue;
        }
        let sub = game.sub(game.archive(a)?);
        let txt = workplace::join_rel(&kind.txt().under(&game.work), &sub)?;
        let wk = workplace::join_rel(&kind.wk().under(&game.work), &sub)?;
        if workplace::files_under(&txt)?.is_empty() && workplace::files_under(&wk)?.is_empty() {
            if first_missing.is_none() {
                first_missing = Some(sub);
            }
            continue;
        }
        workplace::wk_dir(&game.work, kind, &sub, task)?;
        any = true;
    }
    if !any {
        let sub = first_missing.unwrap_or_default();
        workplace::wk_dir(&game.work, kind, &sub, task)?;
    }
    Ok(kind.wk().under(&game.work))
}

/// 对每个封包：`base\<封包>` 文件夹在时，先全量验证并在内存中算完所有封包的新内容（None = 没改），
/// 0 失败再统一回封到 `archive\out\`。文件夹里有不属于任何成员的文件、顶层有未知封包目录或有成员失败时，
/// 任何封包都不写盘。
fn rebuild(
    game: &Game, arcs: &[String], base: &Path, task: &Task, files: impl Fn(&str, &Path) -> Result<Vec<PathBuf>>,
    one: impl Fn(&Archive, usize, &str, &Path) -> Result<Option<Vec<u8>>> + Sync,
) -> Result<Rebuilt> {
    rebuild_inner(game, arcs, base, true, task, files, one)
}

fn rebuild_inner(
    game: &Game, arcs: &[String], base: &Path, emit_lines: bool, task: &Task, files: impl Fn(&str, &Path) -> Result<Vec<PathBuf>>,
    one: impl Fn(&Archive, usize, &str, &Path) -> Result<Option<Vec<u8>>> + Sync,
) -> Result<Rebuilt> {
    if arcs.is_empty() {
        check_unknown_dirs(game, base)?;
    }
    let mut planned: Vec<(usize, BTreeMap<usize, Vec<u8>>)> = Vec::new();
    for a in game.pick(arcs)? {
        task.check()?;
        let arc = game.archive(a)?;
        let dir = base.join(game.sub(arc));
        match std::fs::metadata(&dir) {
            Ok(m) if m.is_dir() => {}
            Ok(_) => continue,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => {
                task.item_failed(arc.name(), &anyhow::Error::new(e).context(dir.display().to_string()))?;
                continue;
            }
        }
        if !readable(arc, task)? {
            continue;
        }
        let list = members(game, a, &[], false)?;
        // 文件 ↔ 成员：一一对应，文件夹里不能有多出来的（HashSet 降至 O(N)）。
        let claim = || -> Result<Vec<(String, PathBuf)>> {
            let mut out = Vec::new();
            for &i in &list {
                let name = &arc.entry(i)?.name;
                out.extend(files(name, &dir)?.into_iter().map(|p| (name.clone(), p)));
            }
            unique_paths(out.iter().map(|(n, p)| (n.as_str(), p.as_path())))?;
            let mut all = Vec::new();
            walk(&dir, &mut all)?;
            let owned: HashSet<String> = out.iter().map(|(_, p)| p.to_string_lossy().to_lowercase()).collect();
            let is_owned = |p: &Path| {
                let mut cur = Some(p);
                while let Some(path) = cur {
                    if path == dir {
                        break;
                    }
                    if owned.contains(&path.to_string_lossy().to_lowercase()) {
                        return true;
                    }
                    cur = path.parent();
                }
                false
            };
            let stray: Vec<String> = all.iter().filter(|p| !is_owned(p)).map(|p| p.to_string_lossy().to_lowercase()).collect();
            anyhow::ensure!(
                stray.is_empty(),
                "{}",
                trf!(
                    "{} 里有 {} 不匹配任何成员，不回封 — 可能改了名：{}",
                    "{} has {} matching no member; not repacked — renamed? {}",
                    vnab_core::log::path(&dir, &game.bases()),
                    items(stray.len(), "文件", "files"),
                    stray.iter().take(10).cloned().collect::<Vec<_>>().join(tr!("，", ", "))
                )
            );
            Ok(out)
        };
        if let Err(e) = claim() {
            task.item_failed(arc.name(), &e)?;
            continue;
        }
        task.stage(&arc.name(), list.len() as u64);
        let changes: Vec<Option<Option<Change>>> = list
            .into_par_iter()
            .map(|i| {
                let name = arc.entry(i).map(|e| e.name.clone()).unwrap_or_default();
                let r = task.each(&name, || Ok(one(arc, i, &name, &dir)?.map(|b| (i, b))));
                task.advance(1);
                r
            })
            .collect::<Result<_, _>>()?;
        task.end_quiet();
        let failed = changes.iter().filter(|c| c.is_none()).count();
        if failed > 0 {
            task.put(Line::error(Cat::Pack, write_aborted(failed)).value(game.shown(&arc.path)));
            continue;
        }
        let changes: BTreeMap<usize, Vec<u8>> = changes.into_iter().flatten().flatten().collect();
        planned.push((a, changes));
    }
    if !task.errors().is_empty() {
        return Ok(Rebuilt::default());
    }
    if emit_lines { repack_all(game, planned, task) } else { repack_all_quiet(game, planned, task) }
}

fn unescape_member_segment(seg: &str) -> String {
    let bytes = seg.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let Ok(s) = std::str::from_utf8(&bytes[i + 1..i + 3])
            && let Ok(v) = u8::from_str_radix(s, 16)
        {
            out.push(v);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8(out).unwrap_or_else(|_| seg.to_owned())
}

fn rel_to_member_name(rel: &Path) -> String {
    rel.components().map(|c| unescape_member_segment(&c.as_os_str().to_string_lossy())).collect::<Vec<_>>().join("/")
}

fn pak_pack(game: &Game, arcs: &[String], sync: bool, task: &Task) -> Result<()> {
    let base = ARCHIVE_UNPACK.under(&game.work);
    if !sync {
        let files = |name: &str, dir: &Path| Ok(vec![member_path(dir, name)?]);
        let done = rebuild(game, arcs, &base, task, files, |arc, i, name, dir| {
            let Some(new) = read_changed(&member_path(dir, name)?)? else { return Ok(None) };
            Ok((new != arc.read(i)?).then_some(new))
        })?;
        done.total(task, Cat::Pack);
        return task.summary();
    }
    if arcs.is_empty() {
        check_unknown_dirs(game, &base)?;
    }
    let mut planned: Vec<(usize, ArchiveOps)> = Vec::new();
    for a in game.pick(arcs)? {
        task.check()?;
        let arc = game.archive(a)?;
        let dir = base.join(game.sub(arc));
        match std::fs::metadata(&dir) {
            Ok(m) if m.is_dir() => {}
            Ok(_) => continue,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => {
                task.item_failed(arc.name(), &anyhow::Error::new(e).context(dir.display().to_string()))?;
                continue;
            }
        }
        if !readable(arc, task)? {
            continue;
        }
        let list = members(game, a, &[], false)?;
        let mut by_path: BTreeMap<String, usize> = BTreeMap::new();
        for &i in &list {
            let p = member_path(&dir, &arc.entry(i)?.name)?;
            by_path.insert(p.to_string_lossy().to_lowercase(), i);
        }
        let mut all_files = Vec::new();
        walk(&dir, &mut all_files)?;
        all_files.sort();
        let mut present: BTreeSet<usize> = BTreeSet::new();
        let mut ops = ArchiveOps::default();
        for path in all_files {
            let key = path.to_string_lossy().to_lowercase();
            let bytes = fsx::read(&path)?;
            if let Some(&idx) = by_path.get(&key) {
                present.insert(idx);
                if bytes != arc.read(idx)? {
                    ops.changes.insert(idx, bytes);
                }
            } else {
                let rel = path.strip_prefix(&dir).unwrap_or(&path);
                let name = rel_to_member_name(rel);
                ops.add.push((name, bytes));
            }
        }
        for &i in &list {
            if !present.contains(&i) {
                ops.remove.insert(i);
            }
        }
        planned.push((a, ops));
    }
    let done = repack_all_ops(game, planned, task)?;
    done.total(task, Cat::Pack);
    task.summary()
}

fn pak_build(dir: &Path, out: &Path, scheme: &crate::keys::Scheme, task: &Task) -> Result<()> {
    anyhow::ensure!(dir.is_dir(), "{}", trf!("{} 不是目录", "{} is not a directory", dir.display()));
    let mut all = Vec::new();
    walk(dir, &mut all)?;
    all.sort();
    anyhow::ensure!(!all.is_empty(), "{}", trf!("{} 里没有可打包的文件", "{} has no files to pack", dir.display()));
    let mut files = Vec::with_capacity(all.len());
    for p in all {
        let rel = p.strip_prefix(dir).unwrap_or(&p);
        let name = rel_to_member_name(rel);
        files.push((name, fsx::read(&p)?));
    }
    Archive::create_new(&files, scheme, out)?;
    let n = files.len();
    task.total(Line::ok(Cat::Pack, tr!("新建", "Created")).to(out, &[]).value(qty(n, "成员", "members")));
    Ok(())
}

/// 成员的文本放在哪。
pub fn text_path(dir: &Path, name: &str) -> Result<PathBuf> {
    member_path(dir, &format!("{name}.txt"))
}

/// 反编译出来的源码放在哪：扩展名不是 `.tjs` 的加上。
fn source_path(dir: &Path, name: &str) -> Result<PathBuf> {
    if game::ext_of(name) == "tjs" { member_path(dir, name) } else { member_path(dir, &format!("{name}.tjs")) }
}

fn scr_source(game: &Game, arcs: &[String], only: &[String], task: &Task) -> Result<()> {
    let out = Out { dir: SCR_SRC, path: source_path, noun: SCRIPTS };
    let (archives, total) = each_script(game, arcs, only, &out, task, |arc, i, name, dir| {
        if ops::detect(&arc.head(i, 64)?) != ops::Kind::Tjs2 {
            return Ok(false);
        }
        let b = arc.read(i)?;
        // 带 BOM：引擎把它当 UTF-8 读。
        let text = decompile::source(&b)?.replace('\n', "\r\n");
        fsx::write(&source_path(dir, name)?, format!("\u{FEFF}{text}").as_bytes())?;
        Ok(true)
    })?;
    put_total(task, Line::ok(Cat::Export, archives_and(archives, total, SCRIPTS)));
    task.summary()
}

fn scr_compile(game: &Game, arcs: &[String], only: &[String], task: &Task) -> Result<()> {
    let picked = game.pick(arcs)?;
    check_only(game, &picked, only, false)?;
    let mut planned: Vec<(usize, BTreeMap<usize, Vec<u8>>)> = Vec::new();
    for a in picked {
        task.check()?;
        let arc = game.archive(a)?;
        let dir = out_dir(game, SCR_SRC, arc);
        if !dir.is_dir() || !readable(arc, task)? {
            continue;
        }
        let list = members(game, a, only, false)?;
        let mut changes = BTreeMap::new();
        task.stage(&arc.name(), list.len() as u64);
        for i in list {
            let name = arc.entry(i)?.name.clone();
            let res = task.each(&name, || -> Result<Option<Vec<u8>>> {
                let file = source_path(&dir, &name)?;
                let Some(raw) = read_changed(&file)? else { return Ok(None) };
                let src = exact_text(&file, raw)?;
                let old = arc.read(i)?;
                // 仅当原成员为 TJS2 字节码且反编译源码与当前工作源码不同时重新编译。
                if ops::detect(&old) == ops::Kind::Tjs2
                    && let Ok(orig_src) = decompile::source(&old)
                    && orig_src.replace("\r\n", "\n") == src.replace("\r\n", "\n")
                {
                    return Ok(None);
                }
                let bytecode = crate::tjs::compile::compile_source(&src, &name)?;
                Ok((bytecode != old).then_some(bytecode))
            })?;
            task.advance(1);
            if let Some(Some(b)) = res {
                changes.insert(i, b);
            }
        }
        task.end_quiet();
        if !changes.is_empty() {
            planned.push((a, changes));
        }
    }
    let done = repack_all(game, planned, task)?;
    done.total(task, Cat::Import);
    task.summary()
}

fn scr_export(game: &Game, arcs: &[String], read: Option<Codepage>, only: &[String], task: &Task) -> Result<()> {
    let read = read.or(game.encoding);
    let out = Out { dir: Text::Scr.txt(), path: text_path, noun: FILES };
    let (archives, total) = each_script(game, arcs, only, &out, task, |arc, i, name, dir| {
        let kind = ops::detect_member(name, &arc.head(i, 64)?);
        if !ops::is_script(kind) {
            return Ok(false);
        }
        let b = arc.read(i)?;
        let (text, note) = ops::to_text_opts(name, &b, read, game.psb_key, &game.datapack_iv)?;
        fsx::write(&text_path(dir, name)?, text.as_bytes())?;
        if let Some(note) = note {
            // 文本按读取编码存在无法解码的字节时报错；TJS2 回退反汇编仅作提示。
            if kind == ops::Kind::Text {
                anyhow::bail!("{note}");
            }
            task.info(Cat::Note, format!("{name}：{note}"));
        }
        Ok(true)
    })?;
    put_total(task, Line::ok(Cat::Export, archives_and(archives, total, FILES)));
    task.summary()
}

/// 导出到哪：工作目录下的子目录、成员的输出文件（核对撞名用）、导出的东西叫什么。
struct Out {
    dir: Dir,
    path: fn(&Path, &str) -> Result<PathBuf>,
    noun: (&'static str, &'static str),
}

/// 各封包的成员逐个导出到 `<dir>\<封包>\`；返回 (导出了东西的封包数, 导出了几个)。
fn each_script(
    game: &Game, arcs: &[String], only: &[String], out: &Out, task: &Task, one: impl Fn(&Archive, usize, &str, &Path) -> Result<bool> + Sync,
) -> Result<(usize, usize)> {
    let (mut archives, mut total) = (0, 0);
    let picked = game.pick(arcs)?;
    let live = live(arcs, only);
    check_only(game, &picked, only, live)?;
    for a in picked {
        task.check()?;
        let arc = game.archive(a)?;
        let list = members(game, a, only, live)?;
        if list.is_empty() || !readable(arc, task)? {
            continue;
        }
        let dir = out_dir(game, out.dir, arc);
        let paths: Vec<(String, PathBuf)> =
            list.iter().map(|&i| Ok((arc.entry(i)?.name.clone(), (out.path)(&dir, &arc.entry(i)?.name)?))).collect::<Result<_>>()?;
        if let Err(e) = unique_paths(paths.iter().map(|(n, p)| (n.as_str(), p.as_path()))) {
            task.item_failed(arc.name(), &e)?;
            continue;
        }
        task.stage(&arc.name(), list.len() as u64);
        let done: Vec<bool> = list
            .into_par_iter()
            .map(|i| {
                let name = arc.entry(i).map(|e| e.name.clone()).unwrap_or_default();
                let r = task.each(&name, || one(arc, i, &name, &dir));
                task.advance(1);
                r.map(|v| v == Some(true))
            })
            .collect::<Result<_, _>>()?;
        let ok = done.iter().filter(|d| **d).count();
        end_archive(game, arc, task, Cat::Export, &dir, ok, out.noun);
        archives += usize::from(ok > 0);
        total += ok;
    }
    Ok((archives, total))
}

/// 把工作稿 `scr\wk\<封包>\` 里的文本编回并回封（wk 里没有的先从 `scr\txt` 复制，已有的不动）。
/// `read` 是 None 时用引擎自己的读取编码。
pub fn import_scripts(game: &Game, arcs: &[String], read: Option<Codepage>, write: Option<Codepage>, task: &Task) -> Result<Rebuilt> {
    import_scripts_inner(game, arcs, read, write, true, task)
}

/// 静默版脚本回封（供 GUI 单文件保存调用，由外层输出唯一结果行）。
pub(crate) fn import_scripts_quiet(game: &Game, arcs: &[String], read: Option<Codepage>, write: Option<Codepage>, task: &Task) -> Result<Rebuilt> {
    import_scripts_inner(game, arcs, read, write, false, task)
}

fn import_scripts_inner(game: &Game, arcs: &[String], read: Option<Codepage>, write: Option<Codepage>, emit_lines: bool, task: &Task) -> Result<Rebuilt> {
    let read = read.or(game.encoding);
    let files = |name: &str, dir: &Path| Ok(vec![text_path(dir, name)?]);
    let wk = prepare_wk(game, arcs, Text::Scr, task)?;
    rebuild_inner(game, arcs, &wk, emit_lines, task, files, |arc, i, name, dir| {
        let file = text_path(dir, name)?;
        let Some(raw) = read_changed(&file)? else { return Ok(None) };
        let old = arc.read(i)?;
        anyhow::ensure!(
            ops::is_script(ops::detect_member(name, &old)),
            "{}",
            trf!(
                "{} 对应的成员不是脚本或文本，不能写回",
                "the member of {} is not a script or text; it cannot be imported",
                vnab_core::log::path(&file, &game.bases())
            )
        );
        ops::from_text_opts(name, &old, &exact_text(&file, raw)?, read, write, game.psb_key, &game.datapack_iv)
    })
}

/// 读出来的文本，换行原样（文本要和原来逐字比）。
pub(super) fn exact_text(file: &Path, raw: Vec<u8>) -> Result<String> {
    let t = String::from_utf8(raw).with_context(|| trf!("{} 不是 UTF-8", "{} is not UTF-8", file.display()))?;
    Ok(t.strip_prefix('\u{FEFF}').map(str::to_owned).unwrap_or(t))
}

fn scr_import(game: &Game, arcs: &[String], read: Option<Codepage>, write: Option<Codepage>, task: &Task) -> Result<()> {
    import_scripts(game, arcs, read, write, task)?.total(task, Cat::Import);
    task.summary()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::images;
    use crate::keys::Scheme;

    #[test]
    fn psb_key_accepts_freemote_decimal_and_explicit_hex() {
        assert_eq!(parse_psb_key("742877301").unwrap(), 0x2C47_6875);
        assert_eq!(parse_psb_key("0x2C476875").unwrap(), 742_877_301);
        assert_eq!(parse_psb_key("2C476875").unwrap(), 742_877_301);
        assert!(parse_psb_key("4294967296").is_err());
    }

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
    fn member_names_stay_inside() {
        let d = Path::new("x");
        assert_eq!(member_path(d, "cg\\a.png").unwrap(), d.join("cg").join("a.png"));
        assert_eq!(member_path(d, "./a//b?.txt").unwrap(), d.join("a").join("b%3F.txt"));
        assert_eq!(member_path(d, "c:x/d.").unwrap(), d.join("c%3Ax").join("d%2E"));
        for bad in ["", ".", "..", "a\\..\\b", "/"] {
            assert!(member_path(d, bad).is_err(), "{bad}");
        }
        // `%` 本身也转义：`b?` 和 `b%3F` 不撞；设备名转义头一个字。
        assert_ne!(member_path(d, "b?").unwrap(), member_path(d, "b%3F").unwrap());
        assert_eq!(member_path(d, "con.txt").unwrap(), d.join("%63on.txt"));
        assert_eq!(member_path(d, "com1").unwrap(), d.join("%63om1"));
        assert_eq!(member_path(d, "console.txt").unwrap(), d.join("console.txt"));
        // 不分大小写撞了：报错。
        let (a, b) = (member_path(d, "A.txt").unwrap(), member_path(d, "a.TXT").unwrap());
        assert!(unique_paths([("A.txt", a.as_path()), ("a.TXT", b.as_path())]).is_err());
        assert!(unique_paths([("A.txt", a.as_path())]).is_ok());
    }

    /// 回封：工作目录里有不匹配成员的文件、有成员失败、改过的文件读不了（不是“没有”）：都不写封包，命令失败。
    #[test]
    fn repack_refuses_partial_work() {
        let _ui = crate::UI_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let t = crate::game::tests::make("cmdbad");
        let d = &t.0;
        let w = d.join("workplace");
        let args = |c: &[&str]| [vec!["-g".to_owned(), d.display().to_string()], c.iter().map(|s| (*s).to_owned()).collect()].concat();
        // 还没导出：txt、wk 都没有，报错。
        assert!(run(&args(&["scr", "import", "data"]), &Task::silent()).is_err());
        run_in(d, &["scr", "export", "data"]);
        let out = ARCHIVE_OUT.under(&w).join("data.xp3");
        let (txt, dir) = (Text::Scr.txt().under(&w).join("data"), Text::Scr.wk().under(&w).join("data"));
        let ks = dir.join("scenario").join("a.ks.txt");
        let text = std::fs::read_to_string(txt.join("scenario").join("a.ks.txt")).unwrap();
        fsx::write(&ks, text.replace("地の文", "旁白").as_bytes()).unwrap();
        // 多出来的文件。
        std::fs::write(dir.join("renamed.txt"), "x").unwrap();
        assert!(run(&args(&["scr", "import", "data"]), &Task::silent()).is_err() && !out.exists());
        std::fs::remove_file(dir.join("renamed.txt")).unwrap();
        // 一个成员失败（PSB 的文本写坏了）：别的改动也不回封。
        let bad = std::fs::read_dir(dir.join("evimage")).unwrap().flatten().map(|e| e.path()).find(|p| p.to_string_lossy().ends_with(".dpak.txt")).unwrap();
        std::fs::write(&bad, "not a psb text {").unwrap();
        assert!(run(&args(&["scr", "import", "data"]), &Task::silent()).is_err() && !out.exists());
        // 删掉的工作稿下次从 txt 复制回来（没改）。
        std::fs::remove_file(&bad).unwrap();
        run_in(d, &["scr", "import", "data"]);
        assert!(out.exists() && bad.is_file());
        // 改过的工作稿不被覆盖。
        assert!(std::fs::read_to_string(&ks).unwrap().contains("旁白"));
        // --only 写了不存在的成员。
        assert!(run(&args(&["pak", "extract", "--only", "nope.txt"]), &Task::silent()).is_err());
        // 认不出的过滤器写法。
        assert!(run(&args(&["--filter", "xor:1", "info"]), &Task::silent()).is_err());
    }

    /// 全部命令在一个小游戏上跑一遍：不改时什么都不回封，改了只换改过的。
    #[test]
    fn every_command_works() {
        let _ui = crate::UI_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let t = crate::game::tests::make("cmd");
        let d = &t.0;
        let w = d.join("workplace");
        for args in [
            &["info"][..],
            &["pak", "list"],
            &["pak", "extract", "--skip-audio"],
            &["scr", "export"],
            &["scr", "source"],
            &["msg", "export"],
            &["pic", "export"],
            &["pic", "gallery", "--render"],
            &["pak", "pack"],
            &["scr", "import"],
            &["msg", "import"],
        ] {
            run_in(d, args);
        }
        assert!(!ARCHIVE_OUT.under(&w).exists(), "没改就不回封");
        assert!(workplace::gallery(vnab_core::engine::Shelf::Sprite).under(&w).is_dir(), "立绘写到 gallery\\sprite");
        // 修图的目录都建好了，工具不往 fix_pre、fix_do 里写。
        assert!(workplace::PIC_FIX_DO.under(&w).is_dir() && workplace::PIC_FIX_FINISH.under(&w).is_dir());
        let unpack = ARCHIVE_UNPACK.under(&w).join("data");
        assert!(unpack.join("scenario").join("a.ks").is_file() && !unpack.join("bgm").exists());
        run_in(d, &["pak", "extract", "data", "--only", "BGM/m01.wav"]);
        assert!(unpack.join("bgm").join("m01.wav").is_file());

        // 译文：改 wk；重新导出（覆盖 txt）不影响 wk。
        let m = Text::Msg.wk().under(&w).join("data").join("scenario").join("a.ks.txt");
        let text = std::fs::read_to_string(&m).unwrap();
        assert!(text.contains("◆msg◆「おはよう[r]ございます」"), "{text}");
        std::fs::write(&m, text.replace("◆msg◆「おはよう[r]ございます」", "◆msg◆「早上[r]好」")).unwrap();
        run_in(d, &["msg", "export"]);
        assert!(std::fs::read_to_string(&m).unwrap().contains("早上"));
        run_in(d, &["msg", "import"]);
        let found = [crate::keys::Found { scheme: Scheme::Byte { shift: 3 }, from: String::new() }];
        let open = |p: &Path| Archive::open(p, &found).unwrap();
        let out = ARCHIVE_OUT.under(&w).join("data.xp3");
        let (old, new) = (open(&d.join("data.xp3")), open(&out));
        let diff: Vec<&str> = (0..old.entries.len()).filter(|&i| old.read(i).unwrap() != new.read(i).unwrap()).map(|i| old.entries[i].name.as_str()).collect();
        assert_eq!(diff, ["scenario/a.ks"]);
        drop(new);
        // 脚本文本。
        let s = Text::Scr.wk().under(&w).join("data").join("scenario").join("a.ks.txt");
        let text = std::fs::read_to_string(&s).unwrap();
        std::fs::write(&s, text.replace("地の文", "旁白")).unwrap();
        run_in(d, &["scr", "import", "data"]);
        let new = open(&out);
        assert!(ops::to_text(&new.read(new.find("scenario/a.ks").unwrap()).unwrap(), None).unwrap().contains("旁白"));
        drop(new);
        // 图片：pic\png → fix_finish → pic convert → pic\new → pic import。
        let png = PIC_PNG.under(&w).join("data");
        let fin = workplace::PIC_FIX_FINISH.under(&w).join("data");
        let p = png.join("bgimage").join("room.png.png");
        let mut img = images::decode(&std::fs::read(&p).unwrap()).unwrap();
        img.rgba[0] ^= 0x55;
        fsx::write(&fin.join("bgimage").join("room.png.png"), &images::to_png(&img).unwrap()).unwrap();
        // PIMG：pic export 写出 layers.toml 与图层 PNG，复制到 fix_finish 并改一层。
        let pimg_png_dir = png.join("fgimage").join("ch_a.pimg");
        let pimg_fin_dir = fin.join("fgimage").join("ch_a.pimg");
        let manifest: crate::pimg_io::LayersManifest =
            toml::from_str(&std::fs::read_to_string(pimg_png_dir.join(crate::pimg_io::LAYERS_TOML)).unwrap()).unwrap();
        for rel in workplace::files_under(&pimg_png_dir).unwrap() {
            fsx::write(&pimg_fin_dir.join(&rel), &std::fs::read(pimg_png_dir.join(&rel)).unwrap()).unwrap();
        }
        let l1_rel = manifest.layers[1].png.as_ref().unwrap();
        let mut layer = images::decode(&std::fs::read(pimg_fin_dir.join(l1_rel)).unwrap()).unwrap();
        layer.rgba[1] ^= 0x55;
        fsx::write(&pimg_fin_dir.join(l1_rel), &images::to_png(&layer).unwrap()).unwrap();
        // 不匹配任何成员：报错，pic\new 不动。
        let typo = fin.join("bgimage").join("typo.png");
        fsx::write(&typo, b"x").unwrap();
        let args = |c: &[&str]| [vec!["-g".to_owned(), d.display().to_string()], c.iter().map(|s| (*s).to_owned()).collect()].concat();
        assert!(run(&args(&["pic", "convert"]), &Task::silent()).is_err());
        assert!(!PIC_NEW.under(&w).join("data").exists());
        // pic\new 是空的：import 报错。
        assert!(run(&args(&["pic", "import"]), &Task::silent()).is_err());
        std::fs::remove_file(&typo).unwrap();
        run_in(d, &["pic", "convert"]);
        let room = PIC_NEW.under(&w).join("data").join("bgimage").join("room.png");
        assert_eq!(images::decode(&std::fs::read(&room).unwrap()).unwrap(), img);
        // 预览、拼图显示 pic\new 里的图。
        let g = Arc::new(Game::open(Some(d.clone()), None).unwrap());
        let (a, i) = g.find("bgimage/room.png").unwrap();
        assert_eq!(images::decode(&g.picture(a, i).unwrap()).unwrap(), img);
        let arc = crate::browse::tree::ArcRef::new(&g, &g.archives[a].path);
        let loc = vnab_core::browse::Loc::Engine(Arc::new(crate::browse::tree::KrkrLoc::Entry {
            arc,
            index: i,
            member: "bgimage/room.png".into(),
            shown: "bgimage/room.png".into(),
        }));
        let c = crate::browse::content::load(&g, &crate::compose::Cache::default(), &loc, None, &Task::silent()).unwrap();
        assert!(c.notes.contains(&workplace::localized_note()));
        let vnab_core::browse::Body::Image(f) = &c.body else { panic!("{:?}", c.body) };
        assert_eq!(f[0].pixels, img.rgba);
        drop(g);
        run_in(d, &["pic", "import", "data"]);
        let new = open(&out);
        assert_eq!(images::decode(&new.read(new.find("bgimage/room.png").unwrap()).unwrap()).unwrap(), img);
        // 跨管线增量回封：pic import 后仍保留先前 scr import 写进 archive\out\data.xp3 的修改！
        assert!(ops::to_text(&new.read(new.find("scenario/a.ks").unwrap()).unwrap(), None).unwrap().contains("旁白"));
        let psb = crate::psb::Psb::parse(&new.read(new.find("fgimage/ch_a.pimg").unwrap()).unwrap()).unwrap();
        let p = crate::pimg::Pimg::parse(&psb).unwrap();
        assert_eq!(images::decode(p.bytes(&psb, 1).unwrap()).unwrap(), layer);
        drop(new);
        // pic\new 里不匹配任何成员的文件：什么都不写。
        fsx::write(&PIC_NEW.under(&w).join("data").join("nope.tlg"), b"x").unwrap();
        std::fs::remove_file(&out).unwrap();
        assert!(run(&args(&["pic", "import"]), &Task::silent()).is_err() && !out.exists());
        std::fs::remove_file(PIC_NEW.under(&w).join("data").join("nope.tlg")).unwrap();
        // 解包目录里改一个文件。
        std::fs::write(unpack.join("scenario").join("a.ks"), b"new").unwrap();
        run_in(d, &["pak", "pack", "data"]);
        let new = open(&out);
        assert_eq!(new.read(new.find("scenario/a.ks").unwrap()).unwrap(), b"new");
        assert!(!ARCHIVE_OUT.under(&w).join("patch.xp3").exists());
        // 没有 Hxv4：名字的命令说清楚。
        for c in ["recover", "export"] {
            assert!(run(&["-g".into(), d.display().to_string(), "names".into(), c.into()], &Task::silent()).is_err());
        }
    }

    /// 分层图：列图层，按显隐导出整图、导出单层；写在 pic\layers\<成员>\ 里（只供查看）。
    #[test]
    fn layered_pictures() {
        let _ui = crate::UI_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let t = crate::game::tests::make("cmdlayers");
        let d = &t.0;
        let w = d.join("workplace");
        let dir = PIC_LAYERS.under(&w).join("fgimage").join("ch_a.pimg");
        let pixel = |p: &Path| images::decode(&std::fs::read(p).unwrap()).unwrap().rgba[..4].to_vec();
        run_in(d, &["pic", "layers", "ch_a.pimg"]);
        // 文件里写的：笑 + 制服。
        run_in(d, &["pic", "compose", "fgimage/ch_a.pimg"]);
        assert_eq!(pixel(&dir.join("ch_a.png")), [1, 1, 1, 255]);
        // 换成怒（按路径、名字）；隐藏表情组后只剩制服。
        run_in(d, &["pic", "compose", "ch_a.pimg", "--hide", "笑", "--show", "表情/怒", "--out", &w.join("a.png").display().to_string()]);
        assert_eq!(pixel(&w.join("a.png")), [2, 2, 2, 255]);
        run_in(d, &["pic", "compose", "ch_a.pimg", "--arc", "data", "--hide", "0", "--out", &w.join("b.png").display().to_string()]);
        assert_eq!(pixel(&w.join("b.png")), [3, 3, 3, 255]);
        // 只显示裸（同 Alt + 点眼睛）。
        run_in(d, &["pic", "compose", "ch_a.pimg", "--solo", "裸", "--out", &w.join("c.png").display().to_string()]);
        assert_eq!(pixel(&w.join("c.png")), [4, 4, 4, 255]);
        // 单层。
        run_in(d, &["pic", "compose", "ch_a.pimg", "--layer", "怒", "--layer", "4"]);
        assert_eq!((pixel(&dir.join("002_怒.png")), pixel(&dir.join("004_裸.png"))), (vec![2, 2, 2, 255], vec![4, 4, 4, 255]));
        // 出错：不是分层图、没有的层、层组没有自己的图、同一层又显示又隐藏、单层和显隐一起写、找不到的成员。
        for bad in [
            &["pic", "layers", "room.png"][..],
            &["pic", "compose", "ch_a.pimg", "--show", "哭"],
            &["pic", "compose", "ch_a.pimg", "--layer", "表情"],
            &["pic", "compose", "ch_a.pimg", "--show", "笑", "--hide", "1"],
            &["pic", "compose", "ch_a.pimg", "--layer", "笑", "--hide", "1"],
            &["pic", "compose", "nope.pimg"],
            &["pic", "compose", "ch_a.pimg", "--arc", "patch"],
        ] {
            let mut v = vec!["-g".to_owned(), d.display().to_string()];
            v.extend(bad.iter().map(|s| (*s).to_owned()));
            assert!(run(&v, &Task::silent()).is_err(), "{bad:?}");
        }
    }

    /// `info --all` / `info --toml`（超过 10 个封包不截断）、`pic/msg` 的 `check_only`、指定封包的 `prepare_wk` 范围、
    /// 多封包原子回封失败回滚、顶层未知封包目录拦截。
    #[test]
    fn info_report_scoped_wk_check_only_and_atomic_repack() {
        use std::sync::Mutex;
        use vnab_core::log::Record;
        use vnab_core::task::Sink;

        #[derive(Clone, Default)]
        struct Capture(Arc<Mutex<Vec<String>>>);
        impl Sink for Capture {
            fn stdout(&self, text: &str) {
                self.0.lock().unwrap().push(text.to_owned());
            }
            fn record(&self, r: &Record) {
                if let Record::Line(l) = r {
                    self.0.lock().unwrap().push(l.text.clone());
                } else if let Record::Group(g) = r {
                    for (_, _, t) in Record::Group(g.clone()).flatten() {
                        self.0.lock().unwrap().push(t);
                    }
                }
            }
        }

        let _ui = crate::UI_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        // 1) info --all 与 info --toml：12 个封包全部完整输出，TOML 可反序列化为 InfoReport。
        let t12 = crate::samples::TempDir::new("cmd-info12");
        let files: [(&str, &[u8], bool); 1] = [("a.txt", b"hi", false)];
        for i in 0..12 {
            crate::xp3::tests::create(&files, &Scheme::Plain, &t12.0.join(format!("arc{i:02}.xp3")));
        }
        let cap = Capture::default();
        run(&["-g".into(), t12.0.display().to_string(), "info".into(), "--all".into()], &Task::new(cap.clone())).unwrap();
        let all_lines = cap.0.lock().unwrap().join("\n");
        for i in 0..12 {
            assert!(all_lines.contains(&format!("arc{i:02}.xp3")), "missing arc{i:02}.xp3 in --all");
        }
        let cap_toml = Capture::default();
        run(&["-g".into(), t12.0.display().to_string(), "info".into(), "--toml".into()], &Task::new(cap_toml.clone())).unwrap();
        let toml_text = cap_toml.0.lock().unwrap().join("\n");
        let parsed: InfoReport = toml::from_str(&toml_text).unwrap_or_else(|e| panic!("bad toml: {e}\n{toml_text}"));
        assert_eq!(parsed.archives.len(), 12);

        // 2) pic export / msg export 的 --only 不存在时报错。
        let t = crate::samples::TempDir::new("cmd-atomic");
        let a_files: [(&str, &[u8], bool); 1] = [("scenario/a.ks", "\u{FEFF}台词一[p]\r\n".as_bytes(), false)];
        let b_files: [(&str, &[u8], bool); 1] = [("scenario/b.ks", "\u{FEFF}台词二[p]\r\n".as_bytes(), false)];
        crate::xp3::tests::create(&a_files, &Scheme::Plain, &t.0.join("a.xp3"));
        crate::xp3::tests::create(&b_files, &Scheme::Plain, &t.0.join("b.xp3"));
        let w = t.0.join("workplace");
        let run_err = |c: &[&str]| {
            let mut v = vec!["-g".to_owned(), t.0.display().to_string()];
            v.extend(c.iter().map(|s| (*s).to_owned()));
            run(&v, &Task::silent()).is_err()
        };
        assert!(run_err(&["pic", "export", "--only", "nope.png"]));
        assert!(run_err(&["msg", "export", "--only", "nope.ks"]));

        // 3) 指定单封包回封：prepare_wk 只复制选中的封包 a，不复制未选中的 b。
        run_in(&t.0, &["scr", "export"]);
        let wk_a = Text::Scr.wk().under(&w).join("a");
        let wk_b = Text::Scr.wk().under(&w).join("b");
        run_in(&t.0, &["scr", "import", "a"]);
        assert!(wk_a.is_dir() && !wk_b.exists(), "单封包回封不应复制未选中封包到 wk");

        // 4) 顶层未知封包目录拦截：scr\wk\typo 阻止全量回封。
        std::fs::create_dir_all(Text::Scr.wk().under(&w).join("typo")).unwrap();
        assert!(run_err(&["scr", "import"]));
        std::fs::remove_dir_all(Text::Scr.wk().under(&w).join("typo")).unwrap();

        // 5) 多封包原子回封：a 有有效改动，b 含非法 UTF-8 导致 b 失败 → a 也不能写入 archive\out。
        let out_a = ARCHIVE_OUT.under(&w).join("a.xp3");
        let out_b = ARCHIVE_OUT.under(&w).join("b.xp3");
        fsx::write(&wk_a.join("scenario").join("a.ks.txt"), "已改一[p]\r\n".as_bytes()).unwrap();
        fsx::write(&wk_b.join("scenario").join("b.ks.txt"), &[0xFF, 0xFE, 0xFF]).unwrap();
        assert!(run_err(&["scr", "import"]));
        assert!(!out_a.exists() && !out_b.exists(), "第二个封包失败时第一个封包也不能落盘");
    }

    /// 增量回封（跨管线累积）、`pak pack --sync`（增删改 + Hxv4 拒绝增删）、`pak build`、`scr compile`、
    /// `.pimg` 的 `.psd` / 旧式目录转回，以及磁盘缓存失效验证。
    #[test]
    fn incremental_sync_build_compile_and_cache_invalidation() {
        let _ui = crate::UI_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let t = crate::game::tests::make("wave2a_flow");
        let d = &t.0;
        let w = d.join("workplace");
        let found = [crate::keys::Found { scheme: Scheme::Byte { shift: 3 }, from: String::new() }];
        let out = ARCHIVE_OUT.under(&w).join("data.xp3");
        let init_bc = crate::tjs::compile::compile_source("var baseFlag = 1;", "system/init.tjs").unwrap();
        let code_xp3 = d.join("code.xp3");
        crate::xp3::tests::create(&[("system/init.tjs", &init_bc, false)], &Scheme::Byte { shift: 3 }, &code_xp3);

        // 1) pak build 从零打包新 XP3（不依赖 -g）
        let src_dir = w.join("fresh_dir");
        fsx::write(&src_dir.join("sub").join("hello.txt"), b"hello xp3").unwrap();
        fsx::write(&src_dir.join("data.bin"), b"0123456789abcdef0123456789abcdef").unwrap();
        let built_xp3 = w.join("built.xp3");
        run(&["pak".into(), "build".into(), src_dir.display().to_string(), built_xp3.display().to_string()], &Task::silent()).unwrap();
        let built_arc = Archive::open(&built_xp3, &[crate::keys::Found { scheme: Scheme::Plain, from: String::new() }]).unwrap();
        assert_eq!(built_arc.read(built_arc.find("sub/hello.txt").unwrap()).unwrap(), b"hello xp3");
        assert_eq!(built_arc.read(built_arc.find("data.bin").unwrap()).unwrap(), b"0123456789abcdef0123456789abcdef");
        drop(built_arc);

        // 2) pak extract + pak pack --sync：替换、新增、删除成员
        run_in(d, &["pak", "extract", "data"]);
        let unpack = ARCHIVE_UNPACK.under(&w).join("data");
        std::fs::remove_file(unpack.join("bgm").join("m01.wav")).unwrap();
        fsx::write(&unpack.join("extra").join("added.txt"), b"added-content").unwrap();
        run_in(d, &["pak", "pack", "--sync", "data"]);
        let synced = Archive::open(&out, &found).unwrap();
        assert!(synced.find("bgm/m01.wav").is_none(), "deleted member should be removed");
        assert_eq!(synced.read(synced.find("extra/added.txt").unwrap()).unwrap(), b"added-content");
        drop(synced);

        // 3) Hxv4 封包允许原地替换但拒绝新增 / 删除成员
        let mut fake_hxv4 = Archive::open(&d.join("data.xp3"), &found).unwrap();
        fake_hxv4.mark_hxv4_for_test();
        let hxv4_out = w.join("hxv4_test.xp3");
        assert!(fake_hxv4.repack_with_ops(&BTreeMap::new(), &[("new.txt".into(), b"x".to_vec())], &BTreeSet::new(), &hxv4_out).is_err());
        assert!(fake_hxv4.repack_with_ops(&BTreeMap::new(), &[], &BTreeSet::from([0]), &hxv4_out).is_err());
        drop(fake_hxv4);

        // 4) scr source + 编辑源码 + scr compile 回封 TJS2 字节码（并在已有 out 上增量保留 added.txt！）
        run_in(d, &["scr", "source", "code"]);
        let src_tjs = SCR_SRC.under(&w).join("code").join("system").join("init.tjs");
        let edited_src = format!("{}\r\nvar extraFlag = 42;\r\n", std::fs::read_to_string(&src_tjs).unwrap());
        std::fs::write(&src_tjs, edited_src).unwrap();
        run_in(d, &["scr", "compile", "code"]);
        let out_code = ARCHIVE_OUT.under(&w).join("code.xp3");
        let compiled_arc = Archive::open(&out_code, &found).unwrap();
        let init_bytes = compiled_arc.read(compiled_arc.find("system/init.tjs").unwrap()).unwrap();
        assert!(crate::tjs2::is_tjs2(&init_bytes));
        assert!(crate::tjs::decompile::source(&init_bytes).unwrap().contains("extraFlag"));
        drop(compiled_arc);
        // 核实此前 data.xp3 的 added.txt 未被破坏
        let still_data = Archive::open(&out, &found).unwrap();
        assert_eq!(still_data.read(still_data.find("extra/added.txt").unwrap()).unwrap(), b"added-content");
        drop(still_data);

        // 5) pic convert 支持 .psd 导入与旧式 <键>.png 目录导入
        let orig_pimg_bytes = {
            let a = Archive::open(&d.join("data.xp3"), &found).unwrap();
            a.read(a.find("fgimage/ch_a.pimg").unwrap()).unwrap()
        };
        let fin = workplace::PIC_FIX_FINISH.under(&w).join("data");
        let psd_file = fin.join("fgimage").join("ch_a.pimg.psd");
        crate::pimg_io::export_psd(&crate::psb::Psb::parse(&orig_pimg_bytes).unwrap(), &psd_file).unwrap();
        let mut doc = vnab_kit::psd::read(&std::fs::read(&psd_file).unwrap()).unwrap();
        doc.layers.push(vnab_kit::psd::PsdLayer {
            name: "psd_added".into(),
            kind: vnab_kit::psd::PsdLayerKind::Image { left: 0, top: 0, width: 1, height: 1, rgba: vec![12, 34, 56, 255] },
            opacity: 255,
            visible: true,
            blend: *b"norm",
            layer_id: None,
            ..Default::default()
        });
        fsx::write(&psd_file, &vnab_kit::psd::write(&doc).unwrap()).unwrap();
        run_in(d, &["pic", "convert"]);
        let new_pimg = crate::psb::Psb::parse(&std::fs::read(PIC_NEW.under(&w).join("data").join("fgimage").join("ch_a.pimg")).unwrap()).unwrap();
        assert!(crate::pimg::Pimg::parse(&new_pimg).unwrap().layers.iter().any(|l| l.name == "psd_added"));

        // 6) 本地缓存池：重复打开命中缓存，封包改动后自动失效重建。
        let g1 = Game::open(Some(d.clone()), None).unwrap();
        let g2 = Game::open(Some(d.clone()), None).unwrap();
        assert_eq!(g1.archives.len(), g2.archives.len());
        drop(g1);
        drop(g2);
        // 修改 patch.xp3 添加新成员（文件长度变化）→ 缓存戳记变化，新成员立即可见。
        let patch_path = d.join("patch.xp3");
        let patch_arc = Archive::open(&patch_path, &[crate::keys::Found { scheme: Scheme::Plain, from: String::new() }]).unwrap();
        let patched_tmp = w.join("patch_new.xp3");
        patch_arc.repack_with_ops(&BTreeMap::new(), &[("fresh_cache_test.txt".into(), b"hello-cache".to_vec())], &BTreeSet::new(), &patched_tmp).unwrap();
        drop(patch_arc);
        std::fs::rename(&patched_tmp, &patch_path).unwrap();
        let g3 = Game::open(Some(d.clone()), None).unwrap();
        assert!(g3.find("fresh_cache_test.txt").is_some(), "archive modification must invalidate XP3 cache");
    }
}
