//! 命令行：`vnab eagls [-g 游戏目录] [-w 工作目录] [-j 线程数] <命令>`。
//! `-h` 是全部命令和参数（[`help::full`]，中英文跟界面语言）。
//!
//! | 命令 | 作用 | 读 → 写（工作目录下，见 [`vnab_core::workplace`]） |
//! |---|---|---|
//! | `info` | 游戏概览：密钥与来源、各封包的布局、容量、种子、成员种类 | — |
//! | `pak list [封包…]` | 列成员 | — |
//! | `pak extract [封包…]` | 解包（成员原样） | `archive\unpack\<封包>\` |
//! | `pak pack [封包…]` | 回封：解包目录里与原成员不同的文件换进去 | `archive\unpack` → `archive\out\<封包>.idx/.pak` |
//! | `scr export [封包…]` | 脚本导出成可编辑文本 | `scr\txt\<封包>\<成员>.txt` |
//! | `scr import [封包…]` | 改过的文本写回并回封 | `scr\wk` → `archive\out\` |
//! | `msg export [封包…]` | 翻译文本（◇◆ 双行）导出 | `msg\txt\<封包>\<成员>.txt` |
//! | `msg import [封包…]` | 译文回注并回封 | `msg\wk` → `archive\out\` |
//! | `pic export [封包…]` | GR 图片导出 PNG | `pic\png\<封包>\<成员>.png` |
//! | `pic convert [封包…]` | 修好的 PNG 转回 GR / BMP | `pic\fix_finish` → `pic\new\<封包>\<成员>` |
//! | `pic import [封包…]` | 用 `pic\new` 的图回封 | `pic\new` → `archive\out\` |
//! | `pic gallery [--render]` | 图库清单 / 合成 | `gallery\{sprite,cg,other}\` |
//! | `pic viewer [--orig]` | 立绘查看器（`pic\new` 里有的图显示汉化后的） | — |
//! | `save export` / `save import` | 存档解开 / 压回 | `save\txt\<存档名>\` / `save\wk` → `save\out\<存档名>` |
//!
//! 文本类导出写 `txt`（覆盖），写回读 `wk`：`wk` 里没有的文件先从 `txt` 复制一份（已有的不动）。
//! 不写封包就是游戏里的全部封包（按成员的种类挑：脚本看内容像不像脚本，图片看内容像不像 GR）。

pub mod help;
mod msg;
pub(crate) mod sav;

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use rayon::prelude::*;
use vnab_core::Task;
use vnab_core::engine::{Ask, MenuEntry};
use vnab_core::log::{self, Cat, Group, Line, Pairs, Table, count};
use vnab_core::workplace::{self, ARCHIVE_OUT, ARCHIVE_UNPACK, PIC_FIX_FINISH, PIC_NEW, PIC_PNG, Text};
use vnab_kit::cli::{Back, Common, InfoArchive, InfoArgs, InfoFact, InfoReport, Tool, read_encoding, undecodable, viewer};
use vnab_kit::pic::Shape;

use crate::browse::archive::OpenArchive;
use crate::classes::Class;
use crate::game::{self, Game, ext_of, stem};
use crate::ini::Category;
use crate::pak::Archive;
use crate::script::{self, Script};
use crate::text::Codepage;
use crate::{fsx, gr, images, png};

/// 这个引擎的命令行。
pub const TOOL: Tool = Tool {
    id: "eagls",
    parser: <Cli as clap::CommandFactory>::command,
    english: help::ENGLISH,
    game: (
        "游戏目录（里面或它的子目录里有 *.idx + *.pak），游戏目录只读不写；默认当前目录",
        "Game directory (has *.idx + *.pak in it or a subdirectory); it is only read, never written; default: the current directory",
    ),
    encodings: (
        "编码：encoding_rs 的全部编码和 UTF-16LE/BE，写名字、别名、WHATWG 标签或 Windows 代码页号都行，如 cp932（= sjis、932）、gbk（= cp936、936）、gb18030、big5、cp949（= euc-kr）、utf-8（= 65001）、euc-jp、windows-1252、koi8-r、utf-16le；读取编码写 auto 时逐个试 cp932、gbk、utf-8，用引擎 exe 的双字节首字节表核对，唯一的才用。不写封包就是游戏里的全部封包（脚本、图片按 EAGLS.INI 写的封包类别认）",
        "Encodings: every encoding_rs encoding plus UTF-16LE/BE, by name, alias, WHATWG label or Windows code page number, e.g. cp932 (= sjis, 932), gbk (= cp936, 936), gb18030, big5, cp949 (= euc-kr), utf-8 (= 65001), euc-jp, windows-1252, koi8-r, utf-16le; auto as a read encoding tries cp932, gbk and utf-8 against the engine exe's lead-byte table and takes the only one that fits. Without archive names every archive of the game is used (scripts and images by the archive categories in EAGLS.INI)",
    ),
};

#[derive(Parser)]
#[command(about = "vnab eagls —— EAGLS 引擎资源工具（PAK 封包 / 脚本 / 翻译文本 / GR 图片 / 存档 / 立绘）")]
struct Cli {
    #[command(flatten)]
    common: Common,
    #[command(flatten)]
    keys: KeyArgs,
    #[command(subcommand)]
    cmd: Cmd,
}

/// 密钥：引擎 exe 里没有引擎的密钥串、也踩不出唯一的一对时由使用者给出（两个一起）。
#[derive(clap::Args)]
struct KeyArgs {
    /// 索引密钥（exe 里没有引擎的密钥串、也踩不出唯一的一对时给出，和 --data-key 一起）
    #[arg(long, global = true, value_name = "密钥")]
    index_key: Option<String>,
    /// 数据密钥（脚本、GR 用的，和 --index-key 一起）
    #[arg(long, global = true, value_name = "密钥")]
    data_key: Option<String>,
}

#[derive(Subcommand)]
enum Cmd {
    /// 游戏概览：密钥与来源、各封包的布局、容量、种子、成员种类
    Info(vnab_kit::cli::InfoArgs),
    /// 封包（.idx + .pak）：列成员、解包、回封
    #[command(subcommand)]
    Pak(PakCmd),
    /// 脚本：导出成可编辑文本、写回
    #[command(subcommand)]
    Scr(ScrCmd),
    /// 翻译文本（◇◆ 双行）：导出、回注
    #[command(subcommand)]
    Msg(msg::MsgCmd),
    /// 存档：解开成状态块、变量和缩略图，改完压回去
    #[command(subcommand)]
    Save(sav::SavCmd),
    /// 图片：GR 导出 PNG、写回，图库清单，立绘查看器
    #[command(subcommand)]
    Pic(PicCmd),
}

#[derive(Subcommand)]
enum PakCmd {
    /// 列成员
    List {
        /// 封包名（如 SCPACK）或 .idx 文件，可多个；默认全部
        arcs: Vec<String>,
    },
    /// 解包（成员原样）到 <工作目录>\archive\unpack\<封包>\
    Extract {
        /// 封包名或 .idx 文件，可多个；默认全部
        arcs: Vec<String>,
        /// 只处理这个成员（成员名，不分大小写），可写多次；默认全部
        #[arg(long, value_name = "成员")]
        only: Vec<String>,
    },
    /// 回封：解包目录里与原成员不同的文件换进去，写到 <工作目录>\archive\out\
    Pack {
        /// 封包名或 .idx 文件，可多个；默认解包目录里有的全部
        arcs: Vec<String>,
        /// 同步新增与删除：解包目录里多出的文件作为新成员加入，缺失的成员从封包删除（受索引上限约束）
        #[arg(long)]
        sync: bool,
    },
}

#[derive(Subcommand)]
enum ScrCmd {
    /// 脚本导出成可编辑文本，写到 <工作目录>\scr\txt\<封包>\<成员>.txt（覆盖）
    Export {
        /// 封包名或 .idx 文件，可多个；默认全部封包里的脚本
        arcs: Vec<String>,
        /// 读取编码（auto 从游戏里试出来，或任一编码名，如 gbk、utf-8、windows-1252、936）
        #[arg(long, value_name = "编码", default_value = "auto")]
        encoding: String,
        /// 正文不排版：一行对应原文一行，语句和逆波兰式都是引擎原来的写法
        #[arg(long)]
        raw: bool,
        /// 只处理这个成员（成员名，不分大小写），可写多次；默认全部
        #[arg(long, value_name = "成员")]
        only: Vec<String>,
    },
    /// 读 <工作目录>\scr\wk\<封包>\ 里的文本（没有的先从 scr\txt 复制）写回，回封到 <工作目录>\archive\out\
    Import {
        /// 封包名或 .idx 文件，可多个；默认全部
        arcs: Vec<String>,
        /// 写回编码（默认按文本里 .encoding 写的）
        #[arg(long, value_name = "编码")]
        encoding: Option<String>,
    },
}

#[derive(Subcommand)]
enum PicCmd {
    /// GR 图片导出 PNG，写到 <工作目录>\pic\png\<封包>\<成员>.png（覆盖），并建好 pic 下的 fix_pre、fix_do、fix_finish、new
    Export {
        /// 封包名或 .idx 文件，可多个；默认全部封包里的图片
        arcs: Vec<String>,
        /// 只处理这个成员（成员名，不分大小写），可写多次；默认全部
        #[arg(long, value_name = "成员")]
        only: Vec<String>,
    },
    /// 转回引擎格式：<工作目录>\pic\fix_finish\<封包>\<成员>.png 按原成员的格式（GR、BMP、PNG）转回，写到 pic\new\<封包>\<成员>；不匹配任何成员的报错
    Convert {
        /// 封包名或 .idx 文件，可多个；默认 fix_finish 里的全部
        arcs: Vec<String>,
        /// 只转这个成员（成员名，不分大小写），可写多次；默认全部
        #[arg(long, value_name = "成员")]
        only: Vec<String>,
    },
    /// 用 <工作目录>\pic\new 里的图替换原成员，回封到 <工作目录>\archive\out\
    Import {
        /// 封包名或 .idx 文件，可多个；默认全部
        arcs: Vec<String>,
    },
    /// 图库：从脚本算出立绘 / CG 的分类清单并列出来
    Gallery {
        /// 把每张图（立绘按身体 + 表情合成好）按查看器的三页写到 <工作目录>\gallery\{sprite,cg,other}\
        #[arg(long)]
        render: bool,
        /// 脚本的读取编码（auto 从游戏里试出来）
        #[arg(long, value_name = "编码", default_value = "auto")]
        encoding: String,
    },
    /// 立绘查看器：两页（立绘、CG）的图形界面；pic\new 里有的图显示汉化后的
    Viewer {
        /// 只看原图（不用 pic\new 里的图）
        #[arg(long)]
        orig: bool,
    },
}
/// 执行一个命令行（引擎 id 之后的参数）。
pub fn run(args: &[String], task: &Task) -> Result<()> {
    let Some(Cli { common, keys, cmd }) = TOOL.open::<Cli>(args, task)? else { return Ok(()) };
    let given = match (keys.index_key, keys.data_key) {
        (Some(i), Some(d)) => Some(crate::crypt::Keys { index: i.into_bytes(), data: d.into_bytes() }),
        (None, None) => None,
        _ => anyhow::bail!("{}", tr!("--index-key 和 --data-key 要一起给", "--index-key and --data-key go together")),
    };
    let game = Game::open(common.game.clone(), common.work.clone(), given)?;
    common.run(|| dispatch(&game, cmd, task))
}

pub(crate) use vnab_kit::cli::qty as counted;

/// 在打开的游戏上执行一个命令。
fn dispatch(game: &Game, cmd: Cmd, task: &Task) -> Result<()> {
    let read = |s: &str| -> Result<Codepage> { game.read_codepage(read_encoding(s)?) };
    match cmd {
        Cmd::Info(a) => info(game, &a, task),
        Cmd::Pak(PakCmd::List { arcs }) => pak_list(game, &arcs, task),
        Cmd::Pak(PakCmd::Extract { arcs, only }) => pak_extract(game, &arcs, &only, task),
        Cmd::Pak(PakCmd::Pack { arcs, sync }) => pak_pack(game, &arcs, sync, task),
        Cmd::Scr(ScrCmd::Export { arcs, encoding, raw, only }) => scr_export(game, &arcs, read(&encoding)?, !raw, &only, task),
        Cmd::Scr(ScrCmd::Import { arcs, encoding }) => scr_import(game, &arcs, encoding.as_deref().map(Codepage::parse).transpose()?, task),
        Cmd::Msg(cmd) => msg::run(game, cmd, task),
        Cmd::Save(cmd) => sav::run(game, cmd, task),
        Cmd::Pic(PicCmd::Export { arcs, only }) => pic_export(game, &arcs, &only, task),
        Cmd::Pic(PicCmd::Convert { arcs, only }) => pic_convert(game, &arcs, &only, task),
        Cmd::Pic(PicCmd::Import { arcs }) => pic_import(game, &arcs, task),
        Cmd::Pic(PicCmd::Gallery { render, encoding }) => gallery(game, render, read(&encoding)?, task),
        Cmd::Pic(PicCmd::Viewer { orig }) => viewer(&game.root, Some(&game.work), orig, task),
    }
}

/// 菜单提问用的列表名：游戏里的封包（参数是 `.idx` 的路径，显示相对游戏目录、不带扩展名的名字）。
pub const CHOICE_ARCHIVES: &str = "archives";

/// 菜单提问的选项（[`vnab_core::engine::Game::menu_choices`]）：(参数值, 显示名)。
pub fn menu_choices(game: &Game, source: &str) -> Result<Vec<(String, String)>> {
    match source {
        CHOICE_ARCHIVES => Ok(game
            .archives()?
            .into_iter()
            .map(|p| (p.display().to_string(), p.strip_prefix(&game.root).unwrap_or(&p).with_extension("").display().to_string()))
            .collect()),
        _ => anyhow::bail!("{}", trf!("没有叫 {source} 的选项列表", "no choice list named {source}")),
    }
}

/// 交互菜单的项（资源浏览器和立绘查看器由 vnab 宿主菜单提供）。
pub fn menu() -> Vec<MenuEntry> {
    let item = |group: &str, title: &str, out: &str, note: &str, args: &[&str]| {
        let mut tail = String::new();
        if !out.is_empty() {
            tail.push_str(&format!("→ {out}"));
        }
        if !note.is_empty() {
            if !tail.is_empty() {
                tail.push_str(" — ");
            }
            tail.push_str(note);
        }
        MenuEntry { group: group.to_owned(), title: title.to_owned(), note: tail, args: args.iter().map(|s| (*s).to_owned()).collect(), asks: Vec::new() }
    };
    let (overview, archives, scripts, images, saves) =
        (tr!("概览", "Overview"), tr!("封包", "Archives"), tr!("脚本与文本", "Scripts and text"), tr!("图片", "Images"), tr!("存档", "Saves"));
    vec![
        item(overview, tr!("游戏信息", "Game info"), "", tr!("密钥、各封包的布局与成员", "keys, layout and members of each archive"), &["info"]),
        // 交互菜单中这两项会先选封包：查看内容选一个，解包可选几个（回车 = 全部，不写封包参数）。
        item(archives, tr!("查看封包内容", "List archive contents"), "", tr!("成员、大小；先选一个封包", "members, sizes; pick one archive"), &["pak", "list"])
            .ask(Ask::Pick { prompt: tr!("封包", "archive").to_owned(), source: CHOICE_ARCHIVES.to_owned(), multi: false, flag: None }),
        item(archives, tr!("解包封包", "Extract archives"), &ARCHIVE_UNPACK.rel(), tr!("可选封包", "pick archives"), &["pak", "extract"]).ask(Ask::Pick {
            prompt: tr!("封包", "archive").to_owned(),
            source: CHOICE_ARCHIVES.to_owned(),
            multi: true,
            flag: None,
        }),
        item(
            archives,
            tr!("回封解包目录", "Repack extracted directories"),
            &ARCHIVE_OUT.rel(),
            tr!("只换改过的成员", "only changed members are replaced"),
            &["pak", "pack"],
        ),
        item(
            scripts,
            tr!("脚本导出成文本", "Export scripts to text"),
            &Text::Scr.txt().rel(),
            tr!("加 --raw 不排版", "add --raw for the engine's own layout"),
            &["scr", "export"],
        ),
        item(scripts, tr!("脚本写回并回封", "Import scripts and repack"), &ARCHIVE_OUT.rel(), &read_wk(Text::Scr), &["scr", "import"]),
        item(scripts, tr!("导出翻译文本", "Export translation text"), &Text::Msg.txt().rel(), tr!("◇◆ 双行", "◇◆ two-line"), &["msg", "export"]),
        item(
            scripts,
            tr!("译文回注并回封", "Inject translation and repack"),
            &ARCHIVE_OUT.rel(),
            &trf!("读 {}；译成中文一般加 --encoding gbk", "reads {}; add --encoding gbk for Chinese", Text::Msg.wk().rel()),
            &["msg", "import"],
        ),
        item(images, tr!("图片导出 PNG", "Export images to PNG"), &PIC_PNG.rel(), tr!("GR、BMP 和 PNG", "GR, BMP and PNG"), &["pic", "export"]),
        item(
            images,
            tr!("修好的 PNG 转回引擎格式", "Convert finished PNGs back to the engine format"),
            &PIC_NEW.rel(),
            &trf!("读 {}", "reads {}", PIC_FIX_FINISH.rel()),
            &["pic", "convert"],
        ),
        item(
            images,
            tr!("用 pic\\new 的图回封", "Repack with the pictures in pic\\new"),
            &ARCHIVE_OUT.rel(),
            tr!("只换改过的", "only changed ones are replaced"),
            &["pic", "import"],
        ),
        item(
            images,
            tr!("图库清单", "Gallery list"),
            "",
            tr!("加 --render 合成好写到 gallery", "add --render to write the composed pictures to gallery"),
            &["pic", "gallery"],
        ),
        item(images, tr!("立绘查看器", "Character viewer"), "", tr!("图形界面", "GUI"), &["pic", "viewer"]),
        item(
            saves,
            tr!("存档解开", "Decode saves"),
            &Text::Save.txt().rel(),
            tr!("状态块、变量、缩略图", "state blocks, variables, thumbnail"),
            &["save", "export"],
        ),
        item(saves, tr!("改好的存档压回", "Encode edited saves"), &workplace::SAVE_OUT.rel(), &read_wk(Text::Save), &["save", "import"]),
    ]
}

/// 路径显示基准：工作目录（输出根）或游戏目录。
pub(crate) fn bases(game: &Game) -> [&Path; 2] {
    [game.work.as_path(), game.root.as_path()]
}

/// 菜单附注：写回读哪个工作稿目录。
fn read_wk(text: Text) -> String {
    trf!("读 {}", "reads {}", text.wk().rel())
}

/// 写回用的工作稿目录 `<wk>\<sub>`：txt 里有、wk 里没有的文件先复制过去（[`workplace::wk_dir`]）。
/// txt 和 wk 里都没有时：`skip` 为真给 None（全部封包里挑有文本的），否则报错。
pub(crate) fn wk_of(game: &Game, text: Text, sub: &str, skip: bool, task: &Task) -> Result<Option<PathBuf>> {
    let has = |d: workplace::Dir| d.under(&game.work).join(sub).is_dir();
    if skip && !has(text.txt()) && !has(text.wk()) {
        return Ok(None);
    }
    workplace::wk_dir(&game.work, text, Path::new(sub), task).map(Some)
}

/// 游戏目录里的东西相对游戏目录写（`Script/SCPACK.idx`）。
fn rel(game: &Game, p: &Path) -> String {
    log::path(p, &[game.root.as_path()])
}

/// 打开封包（只读索引，成员按需从磁盘读）；打不开的记成失败，其余照样处理。
fn open_indexes(game: &Game, paths: &[PathBuf], task: &Task) -> Result<Vec<Arc<OpenArchive>>> {
    let mut out = Vec::new();
    for p in paths {
        task.check()?;
        if let Some(a) = task.each(rel(game, p), || OpenArchive::open(p, game.keys.clone(), &game.root, game.category_of(p), false))? {
            out.push(Arc::new(a));
        }
    }
    Ok(out)
}

/// 各成员的 update：按引擎找资源的次序（散文件在前，见 [`crate::merged`]）。有封包打不开（已记成失败）时算不了，是空的。
fn updates(game: &Game, opened: &[Arc<OpenArchive>], task: &Task) -> Result<HashMap<(PathBuf, usize), String>> {
    if !task.errors().is_empty() {
        return Ok(HashMap::new());
    }
    let open = |p: &Path| -> Result<Arc<OpenArchive>> {
        match opened.iter().find(|a| a.path == p) {
            Some(a) => Ok(a.clone()),
            None => Ok(Arc::new(OpenArchive::open(p, game.keys.clone(), &game.root, game.category_of(p), false)?)),
        }
    };
    Ok(crate::merged::Merged::build(game, open)?.updates())
}

fn info(game: &Game, args: &InfoArgs, task: &Task) -> Result<()> {
    let list = game.archives()?;
    let opened = open_indexes(game, &list, task)?;
    let ups = updates(game, &opened, task)?;

    if args.toml {
        let mut report = InfoReport {
            engine: "eagls".to_owned(),
            title: game::file_name(&game.root),
            game_dir: game.root.clone(),
            work_dir: game.work.clone(),
            extra_columns: vec![
                ("compression".to_owned(), tr!("压缩", "Compression").to_owned(), false),
                ("category".to_owned(), tr!("类别", "Category").to_owned(), false),
                ("rows".to_owned(), tr!("容量", "Rows").to_owned(), true),
                ("layout".to_owned(), tr!("布局", "Layout").to_owned(), false),
                ("seed".to_owned(), tr!("种子", "Seed").to_owned(), false),
                ("kinds".to_owned(), tr!("种类", "Kinds").to_owned(), false),
            ],
            ..InfoReport::default()
        };
        let exe_text = game::exe_summary_text(game);
        if !exe_text.is_empty() {
            report.facts.push(InfoFact::new(tr!("主程序", "Executable"), exe_text));
        }
        if let Ok((w, h)) = game.ini.screen() {
            report.facts.push(InfoFact::new(tr!("画面", "Screen"), format!("{w}×{h}")));
        }
        if let Ok(cp) = game.auto_codepage() {
            report.facts.push(InfoFact::new(tr!("编码", "Encoding"), cp.name()));
        }
        report.facts.push(InfoFact::new(tr!("密钥", "Keys"), game::keys_summary_text(game)));
        report.facts.push(InfoFact::new(tr!("算法", "Algorithms"), game::algo_summary_text()));
        for a in &opened {
            task.check()?;
            let Some(len) = task.each(rel(game, &a.pak), || std::fs::metadata(&a.pak).map(|m| m.len()).with_context(|| a.pak.display().to_string()))? else {
                continue;
            };
            let missing = a.index.missing(len);
            if missing > 0 {
                report.warnings.push(trf!("{}：{}超出文件末尾", "{}: {} past the end of the file", rel(game, &a.pak), counted(missing, "成员", "members")));
            }
            let mut kinds: BTreeMap<String, usize> = BTreeMap::new();
            for e in &a.index.entries {
                *kinds.entry(ext_of(&e.name)).or_default() += 1;
            }
            let kinds: Vec<String> = kinds.iter().map(|(k, n)| format!("{k} {}", count(*n))).collect();
            let n = a.index.entries.len();
            let up = (0..n).filter(|i| ups.contains_key(&(a.path.clone(), *i))).count();
            let mut extra = BTreeMap::new();
            extra.insert("compression".to_owned(), game::archive_compression_summary(a.category, &a.index).to_owned());
            extra.insert("category".to_owned(), game::category_name(a.category).to_owned());
            extra.insert("rows".to_owned(), count(a.index.capacity()));
            extra.insert("layout".to_owned(), a.index.layout.label());
            extra.insert("seed".to_owned(), format!("0x{:08X}", a.index.seed));
            extra.insert("kinds".to_owned(), kinds.join(" · "));
            report.archives.push(InfoArchive {
                path: rel(game, &a.path),
                members: n,
                updated: up,
                size: len,
                encryption: game::archive_encryption_summary(a.category, &a.index).to_owned(),
                extra,
            });
        }
        report.emit(args, task)?;
        return task.summary();
    }

    let (shape_layout, shape_cap) = game.shape;
    let engine_text = match game.generation() {
        Some(tag) => trf!("EAGLS · {tag}（{} × {}）", "EAGLS · {tag} ({} × {})", shape_layout.label(), count(shape_cap)),
        None => trf!("EAGLS（{} × {}）", "EAGLS ({} × {})", shape_layout.label(), count(shape_cap)),
    };
    let mut kv = Pairs::new(game::file_name(&game.root));
    kv.add(tr!("游戏目录", "Game dir"), game.root.display().to_string());
    let work_shown = log::path(&game.work, &[game.root.as_path()]);
    let work_val = if game.work.exists() { work_shown } else { trf!("{work_shown}（未创建）", "{work_shown} (not created)") };
    kv.add(tr!("工作目录", "Work dir"), work_val).full = game.work.display().to_string();
    kv.add(tr!("引擎", "Engine"), engine_text);
    let exe_text = game::exe_summary_text(game);
    if !exe_text.is_empty() {
        kv.add(tr!("主程序", "Executable"), exe_text);
    }
    if let Ok((w, h)) = game.ini.screen() {
        kv.add(tr!("画面", "Screen"), format!("{w}×{h}"));
    }
    match game.auto_codepage() {
        Ok(cp) => {
            kv.add(tr!("编码", "Encoding"), cp.name());
        }
        Err(_) => {
            kv.add(tr!("编码", "Encoding"), tr!("未确定", "Undetermined")).warn = true;
        }
    }
    kv.add(tr!("密钥", "Keys"), game::keys_summary_text(game));
    kv.add(tr!("算法", "Algorithms"), game::algo_summary_text());
    task.put(kv);

    let mut rows = Vec::with_capacity(opened.len());
    let mut warnings = Vec::new();
    let mut total_members = 0usize;
    let mut total_updates = 0usize;
    let mut layout_set = HashSet::new();
    for a in &opened {
        task.check()?;
        let Some(len) = task.each(rel(game, &a.pak), || std::fs::metadata(&a.pak).map(|m| m.len()).with_context(|| a.pak.display().to_string()))? else {
            continue;
        };
        let missing = a.index.missing(len);
        if missing > 0 {
            warnings.push(trf!("{}：{}超出文件末尾", "{}: {} past the end of the file", rel(game, &a.pak), counted(missing, "成员", "members")));
        }
        let n = a.index.entries.len();
        let up = (0..n).filter(|i| ups.contains_key(&(a.path.clone(), *i))).count();
        total_members += n;
        total_updates += up;
        layout_set.insert((a.index.layout.row(), a.index.capacity()));
        rows.push((
            rel(game, &a.path),
            n,
            up,
            len,
            game::archive_compression_summary(a.category, &a.index),
            game::archive_encryption_summary(a.category, &a.index),
            game::category_name(a.category),
            a.index.layout.label(),
        ));
    }
    let any_update = total_updates > 0;
    let mixed_layout = layout_set.len() > 1;
    let members_val = if total_updates > 0 {
        trf!("{}（{}）", "{} ({})", counted(total_members, "成员", "members"), counted(total_updates, "update", "updates"))
    } else {
        counted(total_members, "成员", "members")
    };
    if !rows.is_empty() {
        let mut cols: Vec<&str> = vec![tr!("封包", "Archive"), tr!("成员>", "Members>")];
        if any_update {
            cols.push("update>");
        }
        cols.push(tr!("大小>", "Size>"));
        cols.push(tr!("压缩", "Compression"));
        cols.push(tr!("加密", "Encryption"));
        cols.push(tr!("类别", "Category"));
        if mixed_layout {
            cols.push(tr!("布局", "Layout"));
        }
        let mut table = Table::new(&cols);
        for (shown, n, up, len, comp, enc, cat, lay) in rows {
            let mut r = vec![shown, count(n)];
            if any_update {
                r.push(count(up));
            }
            r.push(log::size(len));
            r.push(comp.to_owned());
            r.push(enc.to_owned());
            r.push(cat.to_owned());
            if mixed_layout {
                r.push(lay);
            }
            table.row(r);
        }
        let mut g = Group::new(Line::info(Cat::Read, counted(opened.len(), "封包", "archives")).value(members_val.clone())).with(table);
        if args.all {
            g = g.all().open();
        }
        task.put(g);
    }
    for w in warnings {
        task.put(Line::warn(Cat::Read, w));
    }
    task.total(Line::ok(Cat::Overview, format!("{} · {members_val}", counted(opened.len(), "封包", "archives"))));
    task.summary()
}

fn pak_list(game: &Game, arcs: &[String], task: &Task) -> Result<()> {
    let opened = open_indexes(game, &game.pick(arcs)?, task)?;
    let ups = updates(game, &opened, task)?;
    let mut members = 0;
    for a in &opened {
        task.check()?;
        let n = a.index.entries.len();
        let total_bytes: u64 = a.index.entries.iter().map(|e| e.size).sum();
        let has = (0..n).any(|i| ups.contains_key(&(a.path.clone(), i)));
        let mut cols = vec![tr!("成员", "Member"), tr!("偏移>", "Offset>"), tr!("大小>", "Size>"), tr!("压缩", "Compression"), tr!("加密", "Encryption")];
        if has {
            cols.push("update");
        }
        let mut table = Table::new(&cols);
        for (i, e) in a.index.entries.iter().enumerate() {
            let mut row = vec![
                e.name.clone(),
                format!("0x{:X}", e.offset),
                log::size(e.size),
                game::member_compression_label(a.category, &e.name).to_owned(),
                game::member_encryption_label(a.category, &e.name).to_owned(),
            ];
            if has {
                row.push(ups.get(&(a.path.clone(), i)).cloned().unwrap_or_default());
            }
            table.row(row);
        }
        members += n;
        let short_lay = match a.index.layout {
            crate::pak::Layout::Short => tr!("短行 28B", "28B rows"),
            crate::pak::Layout::Long => tr!("长行 40B", "40B rows"),
        };
        let head = Line::info(Cat::List, trf!("{}（{short_lay} × {}）", "{} ({short_lay} × {})", rel(game, &a.path), count(a.index.capacity())))
            .value(format!("{} · {}", counted(n, "成员", "members"), log::size(total_bytes)));
        task.put(Group::new(head).all().open().with(table));
    }
    task.total(Line::ok(Cat::List, format!("{} · {}", counted(opened.len(), "封包", "archives"), counted(members, "成员", "members"))));
    task.summary()
}

/// `--only` 选中了第 `i` 个成员没有（没写 `--only` 就是全部）。
fn wanted(only: &[String], arc: &Archive, i: usize) -> bool {
    only.is_empty() || arc.index.entries.get(i).is_some_and(|e| only.iter().any(|o| o.eq_ignore_ascii_case(&e.name)))
}

/// `--only` 写的成员每个都要在选中的封包里有，否则报错（不静默什么都不做）。
fn check_only(only: &[String], arcs: &[&Archive]) -> Result<()> {
    for o in only {
        anyhow::ensure!(
            arcs.iter().any(|a| a.find(o).is_some()),
            "{}",
            trf!("--only {o}：选中的封包里没有这个成员", "--only {o}: no such member in the selected archives")
        );
    }
    Ok(())
}

/// 成员名 → 解包目录下的路径；名字里有 `..`、盘符、路径分隔符这类会跑出 `dir` 的写法时出错。
fn member_path(dir: &Path, name: &str) -> Result<PathBuf> {
    let bad = name.is_empty() || name == "." || name == ".." || name.contains(['\\', '/', ':']);
    anyhow::ensure!(!bad, "{}", trf!("成员名 {name} 不能当文件名", "member name {name} cannot be used as a file name"));
    Ok(dir.join(name))
}

/// 封包里有两个成员的文件名只差大小写：Windows 上解包会互相覆盖，报错。
fn check_names(arc: &Archive) -> Result<()> {
    let mut seen = std::collections::HashSet::new();
    for e in &arc.index.entries {
        anyhow::ensure!(
            seen.insert(e.name.to_lowercase()),
            "{}",
            trf!(
                "{} 里有两个叫 {} 的成员 — 不分大小写，解出来会互相覆盖",
                "{} has two members named {} — case-insensitively; they would overwrite each other",
                arc.name(),
                e.name
            )
        );
    }
    Ok(())
}

fn pak_extract(game: &Game, arcs: &[String], only: &[String], task: &Task) -> Result<()> {
    let bases = bases(game);
    let (mut total, mut archives) = (0, 0);
    let mut opened = Vec::new();
    for p in game.pick(arcs)? {
        opened.push((game.open_archive(&p)?, p));
    }
    check_only(only, &opened.iter().map(|(a, _)| a).collect::<Vec<_>>())?;
    for (arc, p) in &opened {
        task.check()?;
        check_names(arc)?;
        let dir = game.at(ARCHIVE_UNPACK).join(stem(p));
        let picked: Vec<usize> = (0..arc.index.entries.len()).filter(|&i| wanted(only, arc, i)).collect();
        task.stage(&stem(p), picked.len() as u64);
        let done: Vec<bool> = picked
            .into_par_iter()
            .map(|i| {
                let name = arc.index.entries.get(i).map_or_else(String::new, |e| e.name.clone());
                let r = task.each(&name, || fsx::write(&member_path(&dir, &name)?, arc.read(i)?));
                task.advance(1);
                r.map(|v| v.is_some())
            })
            .collect::<Result<_, _>>()?;
        let ok = done.iter().filter(|d| **d).count();
        task.end(Line::ok(Cat::Unpack, stem(p)).to(&dir, &bases).value(counted(ok, "成员", "members")));
        total += ok;
        archives += 1;
    }
    task.total(Line::ok(Cat::Unpack, format!("{} · {}", counted(archives, "封包", "archives"), counted(total, "成员", "members"))));
    task.summary()
}

/// 改过的脚本交给引擎会不会出问题。按游戏里各引擎 exe 的首字节范围读一遍正文：
/// 没有一个 exe 读得对（比如 GBK 正文配没改过范围的 exe）就报错；有的 exe 读错、有的不错，说明要用哪个。
/// 正文长度按 `Game::generation()` 选定的线程缓冲上限严格拦截（老一代 10 万字节、后续世代 50 万字节）。
fn engine_notes(game: &Game, name: &str, s: &Script, cp: Codepage) -> Result<Vec<String>> {
    let mut out = Vec::new();
    let len = s.body.len() + 1;
    let limit = match game.generation() {
        Some("old") => Some(script::BUFFER_OLD),
        Some(_) => Some(script::BUFFER_NEW),
        None => None,
    };
    if let Some(limit) = limit {
        if len > limit {
            anyhow::bail!(
                "{}",
                tr!(
                    format!("{name}：正文 {} 字节，超过当前世代引擎的脚本缓冲上限 {} 字节", count(len), count(limit)),
                    format!(
                        "{name}: the body is {} {}, exceeding this generation's script buffer limit of {} bytes",
                        count(len),
                        vnab_core::log::noun(len, "bytes"),
                        count(limit)
                    )
                )
            );
        }
    } else if len > script::BUFFER_OLD {
        out.push(tr!(
            format!(
                "{name}：正文 {} 字节，超过老一代引擎的脚本缓冲 {} 字节（世代未知；新一代是 {} 字节）",
                count(len),
                count(script::BUFFER_OLD),
                count(script::BUFFER_NEW)
            ),
            format!(
                "{name}: the body is {} {}, more than the older engine's script buffer of {} bytes (generation unknown; newer ones have {})",
                count(len),
                vnab_core::log::noun(len, "bytes"),
                count(script::BUFFER_OLD),
                count(script::BUFFER_NEW)
            )
        ));
    }
    let reads: Vec<(&str, Option<(usize, usize)>)> =
        game.exes().iter().map(|e| (e.name.as_str(), script::engine_misreads(&s.body, cp, &|b| e.lead(b)))).collect();
    if reads.iter().all(|r| r.1.is_some()) {
        let (n, line) = reads.iter().find_map(|r| r.1).unwrap_or_default();
        let exes_zh = reads.iter().map(|r| r.0).collect::<Vec<_>>().join("，");
        let exes_en = reads.iter().map(|r| r.0).collect::<Vec<_>>().join(", ");
        anyhow::bail!(
            "{}",
            tr!(
                format!(
                    "{name}：游戏里的 exe {exes_zh} 按自己的双字节首字节范围读 {} 正文，有 {} 处读错，第一处在第 {line} 行 — 要用改过首字节范围的 exe",
                    cp.name(),
                    count(n)
                ),
                format!(
                    "{name}: the game's {} {exes_en} {} the {} body with {} lead-byte {} in {} {}, first on line {line} — a patched exe is needed",
                    vnab_core::log::noun(reads.len(), "executables"),
                    vnab_core::log::verb(reads.len(), "misreads", "misread"),
                    cp.name(),
                    if reads.len() == 1 { "its" } else { "their" },
                    vnab_core::log::noun(reads.len(), "ranges"),
                    count(n),
                    vnab_core::log::noun(n, "places")
                )
            )
        );
    }
    let bad: Vec<&str> = reads.iter().filter(|r| r.1.is_some()).map(|r| r.0).collect();
    if !bad.is_empty() {
        let good: Vec<&str> = reads.iter().filter(|r| r.1.is_none()).map(|r| r.0).collect();
        out.push(tr!(
            format!("{name}：只有 {} 读得对，{} 会读错", good.join("，"), bad.join("，")),
            format!(
                "{name}: only {} {} it correctly, {} {} it",
                good.join(", "),
                vnab_core::log::verb(good.len(), "reads", "read"),
                bad.join(", "),
                vnab_core::log::verb(bad.len(), "misreads", "misread")
            )
        ));
    }
    Ok(out)
}

/// 解不出的字节（导出成 `{\xHH}`、写回时会报错的那些）：(处数, 清单里的一项)。没有是 None。
pub(crate) fn bad_bytes(name: &str, text: &str, cp: Codepage) -> Option<(usize, String)> {
    let all = crate::text::undecodable_all(text, cp);
    let first = all.first()?;
    Some((all.len(), trf!("{name}：{} 处，第一处 {first}", "{name}: {}, first {first}", count(all.len()))))
}

/// 写回类命令有失败时什么都不写：先写一行“N 项失败，什么都没写”，再列出各项，返回错误。
pub(crate) fn stop_on_failures(task: &Task, cat: Cat) -> Result<()> {
    let n = task.errors().len();
    if n == 0 {
        return Ok(());
    }
    task.error(cat, vnab_kit::cli::nothing_written(n));
    task.summary()
}

/// 把 `changes` 增量原子换进封包，写到 `archive\out\`；没有改动就跳过。返回换了几个成员。
pub(crate) fn repack(game: &Game, arc: &Archive, changes: BTreeMap<usize, Vec<u8>>, task: &Task) -> Result<usize> {
    if changes.is_empty() {
        task.put(Line::info(Cat::Skip, arc.name()).value(tr!("无改动", "No changes")));
        return Ok(0);
    }
    let mut by_name: HashMap<String, Vec<u8>> = HashMap::with_capacity(changes.len());
    for (i, bytes) in changes {
        let name = arc.index.entries.get(i).context(tr!("成员序号越界", "member index out of range"))?.name.clone();
        by_name.insert(name, bytes);
    }
    let count = by_name.len();
    let out = game.at(ARCHIVE_OUT).join(arc.name());
    crate::pak::repack_incremental(&arc.idx_path, &out, &game.keys.index, &by_name, &HashSet::new(), &[])?;
    task.put(Line::ok(Cat::Pack, arc.name()).to(&out, &bases(game)).value(trf!("替换 {}", "{} replaced", counted(count, "成员", "members"))));
    Ok(count)
}

/// 回封每个封包（都没有失败之后才调）：返回 (回封了几个封包, 换了几个成员)。
fn pack_all(game: &Game, work: Vec<(Archive, BTreeMap<usize, Vec<u8>>)>, task: &Task) -> Result<(usize, usize)> {
    let (mut packed, mut replaced) = (0, 0);
    for (arc, changes) in work {
        task.check()?;
        let n = repack(game, &arc, changes, task)?;
        if n > 0 {
            packed += 1;
            replaced += n;
        }
    }
    Ok((packed, replaced))
}

/// 回封的合计行（回封了的才写）。
fn pack_total(task: &Task, cat: Cat, (packed, replaced): (usize, usize)) {
    if packed > 0 {
        task.total(Line::ok(cat, trf!("{} · 替换 {}", "{} · {} replaced", counted(packed, "封包", "archives"), counted(replaced, "成员", "members"))));
    }
}

/// 目录里的文件（名字小写 → 路径）。目录不存在是 None；读不了报错。
fn listing(dir: &Path) -> Result<Option<BTreeMap<String, PathBuf>>> {
    let rd = match std::fs::read_dir(dir) {
        Ok(rd) => rd,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e).with_context(|| dir.display().to_string()),
    };
    let mut out = BTreeMap::new();
    for e in rd {
        let p = e.with_context(|| dir.display().to_string())?.path();
        out.insert(game::file_name(&p).to_lowercase(), p);
    }
    Ok(Some(out))
}

/// 导入完还剩下的文件（没匹配任何成员）：每个记成一项失败（之后 [`stop_on_failures`] 不回封）。
pub(crate) fn leftovers(game: &Game, left: &BTreeMap<String, PathBuf>, task: &Task) -> Result<()> {
    for p in left.values() {
        let e = anyhow::anyhow!("{}", tr!("不匹配封包里的成员 — 改好名字或删掉", "matches no archive member — fix its name or remove it"));
        task.item_failed(log::path(p, &bases(game)), &e)?;
    }
    Ok(())
}

fn pak_pack(game: &Game, arcs: &[String], sync: bool, task: &Task) -> Result<()> {
    let base = game.at(ARCHIVE_UNPACK);
    let picked: Vec<PathBuf> = if arcs.is_empty() { game.archives()?.into_iter().filter(|p| base.join(stem(p)).is_dir()).collect() } else { game.pick(arcs)? };
    if picked.is_empty() {
        anyhow::bail!("{}", trf!("{} 里没有解包好的封包，先 pak extract", "no extracted archives in {}; run pak extract first", ARCHIVE_UNPACK.rel()));
    }
    if !sync {
        let mut work = Vec::new();
        for p in picked {
            task.check()?;
            let arc = game.open_archive(&p)?;
            let dir = base.join(stem(&p));
            let Some(mut files) = listing(&dir)? else {
                anyhow::bail!(
                    "{}",
                    trf!("{} 里没有解包目录 {}，先 pak extract", "no extracted folder {} in {}; run pak extract first", stem(&p), ARCHIVE_UNPACK.rel())
                );
            };
            let mut changes = BTreeMap::new();
            for (i, e) in arc.index.entries.iter().enumerate() {
                task.check()?;
                let Some(path) = files.remove(&e.name.to_lowercase()) else { continue };
                let new = fsx::read(&path)?;
                if new != arc.read(i)? {
                    changes.insert(i, new);
                }
            }
            leftovers(game, &files, task)?;
            work.push((arc, changes));
        }
        stop_on_failures(task, Cat::Pack)?;
        let done = pack_all(game, work, task)?;
        pack_total(task, Cat::Pack, done);
        return task.summary();
    }
    struct SyncJob {
        arc: Archive,
        replace: HashMap<String, Vec<u8>>,
        remove: HashSet<String>,
        extra: Vec<(String, Vec<u8>)>,
    }
    let mut synced: Vec<SyncJob> = Vec::new();
    for p in picked {
        task.check()?;
        let arc = game.open_archive(&p)?;
        let dir = base.join(stem(&p));
        let Some(mut files) = listing(&dir)? else {
            anyhow::bail!(
                "{}",
                trf!("{} 里没有解包目录 {}，先 pak extract", "no extracted folder {} in {}; run pak extract first", stem(&p), ARCHIVE_UNPACK.rel())
            );
        };
        let mut replace = HashMap::new();
        let mut remove = HashSet::new();
        for (i, e) in arc.index.entries.iter().enumerate() {
            task.check()?;
            let Some(path) = files.remove(&e.name.to_lowercase()) else {
                remove.insert(e.name.clone());
                continue;
            };
            if path.is_dir() {
                let err = anyhow::anyhow!("{}", tr!("封包不支持子目录", "archives do not support subdirectories"));
                task.item_failed(log::path(&path, &bases(game)), &err)?;
                continue;
            }
            let new = fsx::read(&path)?;
            if new != arc.read(i)? {
                replace.insert(e.name.clone(), new);
            }
        }
        let mut extra = Vec::new();
        for path in files.into_values() {
            task.check()?;
            if path.is_dir() {
                let err = anyhow::anyhow!("{}", tr!("封包不支持子目录", "archives do not support subdirectories"));
                task.item_failed(log::path(&path, &bases(game)), &err)?;
                continue;
            }
            let name = game::file_name(&path);
            let _ = member_path(&dir, &name)?;
            extra.push((name, fsx::read(&path)?));
        }
        synced.push(SyncJob { arc, replace, remove, extra });
    }
    stop_on_failures(task, Cat::Pack)?;
    let (mut packed, mut touched_total) = (0usize, 0usize);
    for SyncJob { arc, replace, remove, extra } in synced {
        task.check()?;
        if replace.is_empty() && remove.is_empty() && extra.is_empty() {
            task.put(Line::info(Cat::Skip, arc.name()).value(tr!("无改动", "No changes")));
            continue;
        }
        let out = game.at(ARCHIVE_OUT).join(arc.name());
        let touched = crate::pak::repack_incremental(&arc.idx_path, &out, &game.keys.index, &replace, &remove, &extra)?;
        let summary = trf!("替换 {} · 新增 {} · 删除 {}", "Replaced {} · Added {} · Deleted {}", count(replace.len()), count(extra.len()), count(remove.len()));
        task.put(Line::ok(Cat::Pack, arc.name()).to(&out, &bases(game)).value(summary));
        packed += 1;
        touched_total += touched;
    }
    if packed > 0 {
        task.total(Line::ok(
            Cat::Pack,
            trf!("{} · 变更 {}", "{} · {} changed", counted(packed, "封包", "archives"), counted(touched_total, "成员", "members")),
        ));
    }
    task.summary()
}

fn scr_export(game: &Game, arcs: &[String], cp: Codepage, formatted: bool, only: &[String], task: &Task) -> Result<()> {
    let bases = bases(game);
    let (mut total, mut archives, mut places) = (0, 0, 0);
    let catalog = if formatted { Some(crate::script_resources::catalog(game)?) } else { None };
    let mut bad = Vec::new();
    let picked: Vec<PathBuf> = game
        .pick(arcs)?
        .into_iter()
        .filter(|p| {
            arcs.is_empty() || game.category_of(p) == Some(Category::Script) || {
                task.warn(
                    Cat::Skip,
                    trf!("{} 不是脚本封包，里面没有引擎会读的脚本", "{} is not the script archive; it holds no scripts the engine reads", rel(game, p)),
                );
                false
            }
        })
        .collect();
    for p in picked {
        task.check()?;
        if game.category_of(&p) != Some(Category::Script) {
            continue;
        }
        let arc = game.open_archive(&p)?;
        check_only(only, &[&arc])?;
        check_names(&arc)?;
        let dir = game.at(Text::Scr.txt()).join(stem(&p));
        let qualified_dir = p.strip_prefix(&game.root).unwrap_or(&p).to_string_lossy().replace('\\', "/");
        let picked: Vec<usize> = (0..arc.index.entries.len()).filter(|&i| wanted(only, &arc, i)).collect();
        task.stage(&stem(&p), picked.len() as u64);
        let done: Vec<Option<Option<(usize, String)>>> = picked
            .into_par_iter()
            .map(|i| {
                let name = arc.index.entries.get(i).map_or_else(String::new, |e| e.name.clone());
                let r = task.each(&name, || -> Result<Option<(usize, String)>> {
                    let s = Script::parse(arc.read(i)?, &game.keys.data)?;
                    let exported = s.to_text_with(&format!("{}/{name}", arc.name()), cp, formatted);
                    let exported = match catalog.as_deref() {
                        Some(catalog) => crate::resource_notes::annotate(&exported, catalog, &format!("{qualified_dir}/{name}")),
                        None => exported,
                    };
                    fsx::write(&member_path(&dir, &format!("{name}.txt"))?, exported.as_bytes())?;
                    Ok(bad_bytes(&name, &crate::text::decode(&s.body, cp), cp))
                });
                task.advance(1);
                r
            })
            .collect::<Result<_, _>>()?;
        let ok = done.iter().filter(|d| d.is_some()).count();
        for (n, item) in done.into_iter().flatten().flatten() {
            places += n;
            bad.push(item);
        }
        if ok > 0 {
            task.end(Line::ok(Cat::Export, stem(&p)).to(&dir, &bases).value(counted(ok, "脚本", "scripts")));
        } else {
            task.end_quiet();
        }
        total += ok;
        archives += 1;
    }
    if !bad.is_empty() {
        undecodable(task, places, cp.name(), Back::Refused, "--encoding", &bad);
    }
    task.total(Line::ok(Cat::Export, format!("{} · {}", counted(archives, "封包", "archives"), counted(total, "脚本", "scripts"))));
    task.summary()
}

/// 文本编回的结果：要换的成员、要注意的地方、不匹配成员的文件。
pub(crate) type FromText = (BTreeMap<usize, Vec<u8>>, Vec<String>, BTreeMap<String, PathBuf>);

/// 把单份脚本文本编回脚本字节，并按原编码 / 写回编码做 IR、可解码与 exe 兼容性校验（直接接受原脚本字节切片，供单脚本保存复用）。
pub(crate) fn build_script_text_raw(game: &Game, raw: &[u8], name: &str, text: &str, write: Option<Codepage>) -> Result<Option<(Vec<u8>, Vec<String>)>> {
    let (s, from, cp) = Script::from_text_full(text, write)?;
    let original = Script::parse(raw, &game.keys.data)?;
    let new = s.build_over(&original, &game.keys.data)?;
    if new == raw {
        return Ok(None);
    }
    // 原脚本引擎读得懂的（按文本原编码 `from` 解析），改过的也要读得懂（引擎会报“無効な文字列”的语句、没闭合的括号 / 引号）。
    if original.to_ir_with(from).is_ok() {
        s.to_ir_with(cp).context(tr!("改过的脚本里有引擎无法解析的语句", "the edited script has statements the engine cannot read"))?;
    }
    crate::text::check_decodable(&crate::text::decode(&s.body, cp), cp)?;
    Ok(Some((new, engine_notes(game, name, &s, cp)?)))
}

/// 把单份脚本文本编回脚本字节，并按原编码 / 写回编码做 IR、可解码与 exe 兼容性校验。
fn build_script_text(game: &Game, arc: &Archive, i: usize, name: &str, text: &str, write: Option<Codepage>) -> Result<Option<(Vec<u8>, Vec<String>)>> {
    build_script_text_raw(game, arc.read(i)?, name, text, write)
}

/// 把 `dir` 里的脚本文本编回脚本：匹配成员的改过的换进 `changes`；不匹配的文件留在返回值里。
/// 改过的文本里有解不出的字节（`{\xHH}`，读取编码不对时导出的）就报错，不还原成原字节（[`crate::text::check_decodable`]）。
pub(crate) fn scripts_from_text(game: &Game, arc: &Archive, dir: &Path, write: Option<Codepage>, task: &Task) -> Result<FromText> {
    scripts_from_text_with_override(game, arc, dir, None, None, write, task)
}

/// 同 [`scripts_from_text`]，支持先在内存中校验覆盖文本（`override_item`: 小写文件名 `成员.txt` 与内容）
/// 与回退读取 `txt_fallback`（`wk` 中尚无该文件时先在内存中读取 `scr\txt`），不提前改写磁盘上的工作稿。
pub(crate) fn scripts_from_text_with_override(
    game: &Game, arc: &Archive, dir: &Path, txt_fallback: Option<&Path>, override_item: Option<(&str, &str)>, write: Option<Codepage>, task: &Task,
) -> Result<FromText> {
    let mut files = listing(dir)?.unwrap_or_default();
    let mut fallback = match txt_fallback {
        Some(p) => listing(p)?.unwrap_or_default(),
        None => BTreeMap::new(),
    };
    let mut changes = BTreeMap::new();
    let mut notes: Vec<String> = Vec::new();
    for (i, e) in arc.index.entries.iter().enumerate() {
        task.check()?;
        let item = format!("{}.txt", e.name);
        let lower = item.to_lowercase();
        let in_mem = override_item.filter(|(k, _)| *k == lower).map(|(_, v)| v);
        let wk_path = files.remove(&lower);
        let fb_path = fallback.remove(&lower);
        let text = match (in_mem, wk_path, fb_path) {
            (Some(s), _, _) => Some(s.to_owned()),
            (None, Some(path), _) => Some(fsx::read_text(&path)?),
            (None, None, Some(path)) => Some(fsx::read_text(&path)?),
            (None, None, None) => None,
        };
        let Some(text) = text else { continue };
        let built = task.each(&item, || build_script_text(game, arc, i, &e.name, &text, write))?;
        if let Some(Some((new, n))) = built {
            changes.insert(i, new);
            notes.extend(n);
        }
    }
    Ok((changes, notes, files))
}

/// 要注意的地方（改过的脚本超过老引擎的缓冲、只有某些 exe 读得对）。
fn notes_warning(task: &Task, notes: &[String]) {
    if !notes.is_empty() {
        task.warn_list(Cat::Note, counted(notes.len(), "处要注意", "notes"), notes);
    }
}

fn scr_import(game: &Game, arcs: &[String], write: Option<Codepage>, task: &Task) -> Result<()> {
    let mut work = Vec::new();
    let mut notes = Vec::new();
    for p in game.pick(arcs)? {
        task.check()?;
        // 写了封包的：txt、wk 里都没有就报错；没写的：只要有文本的封包。
        let Some(dir) = wk_of(game, Text::Scr, &stem(&p), arcs.is_empty(), task)? else { continue };
        let arc = game.open_archive(&p)?;
        let (changes, n, left) = scripts_from_text(game, &arc, &dir, write, task)?;
        leftovers(game, &left, task)?;
        notes.extend(n);
        work.push((arc, changes));
    }
    if work.is_empty() {
        anyhow::bail!(
            "{}",
            trf!(
                "{} 和 {} 里都没有脚本文本，先 scr export",
                "neither {} nor {} has script text; run scr export first",
                Text::Scr.txt().rel(),
                Text::Scr.wk().rel()
            )
        );
    }
    stop_on_failures(task, Cat::Import)?;
    let done = pack_all(game, work, task)?;
    notes_warning(task, &notes);
    pack_total(task, Cat::Import, done);
    task.summary()
}

fn pic_export(game: &Game, arcs: &[String], only: &[String], task: &Task) -> Result<()> {
    let bases = bases(game);
    let (mut total, mut archives) = (0, 0);
    for p in game.pick(arcs)? {
        task.check()?;
        let category = game.category_of(&p);
        if category != Some(Category::Cg) {
            if !arcs.is_empty() {
                task.warn(
                    Cat::Skip,
                    trf!("{} 不是图片封包，引擎不从这里读图", "{} is not the image archive; the engine reads no images from it", rel(game, &p)),
                );
            }
            continue;
        }
        let arc = game.open_archive(&p)?;
        check_only(only, &[&arc])?;
        check_names(&arc)?;
        let pics: Vec<(usize, images::PicFormat)> = (0..arc.index.entries.len())
            .filter(|&i| wanted(only, &arc, i))
            .filter_map(|i| picture_class(category, &arc.index.entries[i].name).map(|fmt| (i, fmt)))
            .collect();
        if !only.is_empty() && pics.is_empty() {
            anyhow::bail!(
                "{}",
                tr!("--only 选中的成员里没有可导出的图片（GR / BMP / PNG）", "none of the --only members are exportable images (GR / BMP / PNG)")
            );
        }
        workplace::make_pic_dirs(&game.work)?;
        let key = stem(&p);
        let dir = game.at(PIC_PNG).join(&key);
        task.stage(&key, pics.len() as u64);
        let done: Vec<bool> = pics
            .par_iter()
            .map(|&(i, fmt)| {
                let name = arc.index.entries.get(i).map_or_else(String::new, |e| e.name.clone());
                let r = task.each(&name, || -> Result<()> {
                    member_path(&dir, &name)?;
                    let raw = arc.read(i)?;
                    let out_path = workplace::pic_png(&game.work, &key, &name)?;
                    if fmt == images::PicFormat::Png {
                        let _ = png::decode(raw)?;
                        fsx::write(&out_path, raw)
                    } else {
                        let px = images::format_pixels(raw, fmt, &game.keys.data)?;
                        fsx::write(&out_path, &png::encode(&px.rgba, px.width, px.height)?)
                    }
                });
                task.advance(1);
                r.map(|v| v.is_some())
            })
            .collect::<Result<_, _>>()?;
        let ok = done.iter().filter(|d| **d).count();
        task.end(Line::ok(Cat::Export, key.clone()).to(&dir, &bases).value(counted(ok, "张图", "images")));
        total += ok;
        archives += 1;
    }
    if archives == 0 && !arcs.is_empty() {
        anyhow::bail!("{}", tr!("选中的封包里没有图片封包", "none of the selected archives is an image archive"));
    }
    task.total(Line::ok(Cat::Export, format!("{} · {}", counted(archives, "封包", "archives"), counted(total, "张图", "images"))));
    task.summary()
}

/// 图片封包里引擎当图读的成员（GR / BMP / PNG）；别的 None。
fn picture_class(category: Option<Category>, name: &str) -> Option<images::PicFormat> {
    match Class::of(category, name) {
        Class::Gr => Some(images::PicFormat::Gr),
        Class::RawBmp => Some(images::PicFormat::RawBmp),
        Class::Png => Some(images::PicFormat::Png),
        _ => None,
    }
}

/// 改好的 PNG 按原成员的格式转回：PNG 校验后直写，原始 BMP 照写，GR 再压缩加密（种子照旧）。像素和原图一样时给原来的字节。
/// 返回 (字节, 和原图一样)。
pub(crate) fn picture_from_png(raw: &[u8], fmt: images::PicFormat, png_bytes: &[u8], key: &[u8]) -> Result<(Vec<u8>, bool)> {
    if fmt == images::PicFormat::Png {
        let old = png::decode(raw)?;
        let new = png::decode(png_bytes)?;
        if new == old {
            return Ok((raw.to_vec(), true));
        }
        return Ok((png_bytes.to_vec(), false));
    }
    let raw_bmp = fmt == images::PicFormat::RawBmp;
    let bmp = images::image_bmp(raw, raw_bmp, key)?;
    let old = gr::bmp_pixels(&bmp)?;
    let (rgba, width, height) = png::decode(png_bytes)?;
    let new = gr::Pixels { width, height, rgba, bits: old.bits };
    if new == old {
        return Ok((raw.to_vec(), true));
    }
    let out = gr::pixels_bmp(&new, &bmp)?;
    if raw_bmp {
        return Ok((out, false));
    }
    Ok((gr::encode(&out, key, gr::seed_of(raw)?)?, false))
}

/// 游戏里的图片封包：键（`pic\…\<封包>` 的那一级，`.idx` 去掉扩展名，小写）→ `.idx`。
fn picture_archives(game: &Game, arcs: &[String]) -> Result<BTreeMap<String, PathBuf>> {
    let list = if arcs.is_empty() { game.archives()? } else { game.pick(arcs)? };
    let mut out = BTreeMap::new();
    for p in list {
        if game.category_of(&p) == Some(Category::Cg) {
            out.insert(stem(&p).to_lowercase(), p);
        } else if !arcs.is_empty() {
            anyhow::bail!("{}", trf!("{} 不是图片封包，引擎不从这里读图", "{} is not the image archive; the engine reads no images from it", rel(game, &p)));
        }
    }
    Ok(out)
}

/// `pic convert`：`pic\fix_finish` 里修好的 PNG 按原成员的格式转回，写到 `pic\new`（[`vnab_kit::pic`]）。
fn pic_convert(game: &Game, arcs: &[String], only: &[String], task: &Task) -> Result<()> {
    let found = picture_archives(game, arcs)?;
    let mut opened: BTreeMap<String, Archive> = BTreeMap::new();
    for (k, p) in &found {
        opened.insert(k.clone(), game.open_archive(p)?);
    }
    // 只转这些：写了封包、成员时是它们的组合；只写了封包时是这些封包里的全部图。
    let mut labels = Vec::new();
    if !arcs.is_empty() || !only.is_empty() {
        for (k, arc) in &opened {
            check_only(only, &[arc])?;
            let category = game.category_of(&found[k]);
            for e in &arc.index.entries {
                if picture_class(category, &e.name).is_some() && (only.is_empty() || only.iter().any(|o| o.eq_ignore_ascii_case(&e.name))) {
                    labels.push(format!("{}/{}", stem(&found[k]), e.name));
                }
            }
        }
    }
    let all = picture_archives(game, &[])?;
    let members = |key: &str| -> Result<Option<Vec<(String, Shape)>>> {
        let Some(p) = all.get(&key.to_lowercase()) else { return Ok(None) };
        let category = game.category_of(p);
        let arc = game.open_archive(p)?;
        Ok(Some(arc.index.entries.iter().filter(|e| picture_class(category, &e.name).is_some()).map(|e| (e.name.clone(), Shape::Single)).collect()))
    };
    let jobs = vnab_kit::pic::finished(&game.work, &labels, members)?;
    for j in &jobs {
        if let std::collections::btree_map::Entry::Vacant(slot) = opened.entry(j.archive.to_lowercase()) {
            let p = all.get(slot.key()).with_context(|| j.label())?;
            slot.insert(game.open_archive(p)?);
        }
    }
    let converted = vnab_kit::pic::convert(
        &game.work,
        &jobs,
        |j| {
            let k = j.archive.to_lowercase();
            let arc = opened.get(&k).with_context(|| j.label())?;
            let i = arc.find(&j.member).with_context(|| j.label())?;
            let fmt = picture_class(Some(Category::Cg), &j.member).with_context(|| j.label())?;
            picture_from_png(arc.read(i)?, fmt, &fsx::read(&j.path)?, &game.keys.data)
        },
        task,
    )?;
    task.total(Line::ok(Cat::Import, trf!("转回 {}", "Converted {}", counted(converted.outputs.len(), "张图", "images"))).to(&game.at(PIC_NEW), &bases(game)));
    task.summary()
}

/// `pic import`：`pic\new` 里的图替换原成员，回封到 `archive\out`。不匹配游戏里的封包、成员的报错，什么都不写。
fn pic_import(game: &Game, arcs: &[String], task: &Task) -> Result<()> {
    let new = vnab_kit::pic::new_files(&game.work)?;
    if new.is_empty() {
        anyhow::bail!("{}", vnab_kit::pic::nothing_new());
    }
    let wanted_arcs: BTreeMap<String, PathBuf> = picture_archives(game, arcs)?;
    let all = picture_archives(game, &[])?;
    let mut work = Vec::new();
    for (key, files) in &new {
        task.check()?;
        let lower = key.to_lowercase();
        let Some(p) = all.get(&lower) else {
            let e = anyhow::anyhow!("{}", tr!("游戏里没有这个图片封包", "the game has no such image archive"));
            task.item_failed(format!("{}\\{key}", PIC_NEW.rel()), &e)?;
            continue;
        };
        if !arcs.is_empty() && !wanted_arcs.contains_key(&lower) {
            continue;
        }
        let arc = game.open_archive(p)?;
        let mut changes = BTreeMap::new();
        for (member, path) in files {
            let Some(i) = arc.find(member) else {
                let e = anyhow::anyhow!("{}", tr!("不匹配封包里的成员 — 改好名字或删掉", "matches no archive member — fix its name or remove it"));
                task.item_failed(log::path(path, &bases(game)), &e)?;
                continue;
            };
            let bytes = fsx::read(path)?;
            if bytes != arc.read(i)? {
                changes.insert(i, bytes);
            }
        }
        work.push((arc, changes));
    }
    stop_on_failures(task, Cat::Pack)?;
    if work.is_empty() && !arcs.is_empty() {
        anyhow::bail!("{}", trf!("{} 里没有选中封包的图片", "no pictures for the selected archives in {}", PIC_NEW.rel()));
    }
    let done = pack_all(game, work, task)?;
    pack_total(task, Cat::Pack, done);
    task.summary()
}

fn gallery(game: &Game, render: bool, cp: Codepage, task: &Task) -> Result<()> {
    let (data, pictures) = images::load(game, cp, task)?;
    let v = crate::viewer::Viewer::new(data, pictures, game.work.clone());
    vnab_kit::gallery::run(&v, &game.work, &bases(game), render, |_| usize::MAX, task)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 每一项的命令都是命令行里真有的命令（两种语言都能解析），都有帮助。
    #[test]
    fn command_line() {
        let _ui = crate::UI_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        vnab_kit::cli::check(&TOOL, menu).unwrap();
    }

    /// `-h`、`<命令> -h`、没有命令：写帮助，不报错；参数错：报错（按界面语言）。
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
        assert!(member_path(d, "a.dat").is_ok());
        for bad in ["", ".", "..", "a/b", "a\\b", "c:x"] {
            assert!(member_path(d, bad).is_err(), "{bad}");
        }
    }

    /// 写回类命令：目录里不匹配成员的文件、写不回去的文本都让命令失败，archive\out 里什么都不写；
    /// 不存在的 --only、GBK 正文配没改过首字节范围的 exe、翻译文本的原文不匹配：报错。
    /// 写回读工作稿（wk）：wk 里没有的先从 txt 复制，已有的不覆盖，重新导出也不动它；txt、wk 都没有报错。
    #[test]
    fn imports_refuse_leftovers_and_failures() {
        let _ui = crate::UI_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let t = crate::browse::tests::make_game("cmd-import");
        let dir = &t.0;
        let g = |args: &[&str]| {
            let mut v = vec!["-g".to_owned(), dir.display().to_string()];
            v.extend(args.iter().map(|s| (*s).to_owned()));
            run(&v, &Task::silent())
        };
        let w = dir.join("workplace");
        let out = ARCHIVE_OUT.under(&w);
        let read = |p: &Path| std::fs::read_to_string(p).unwrap();
        // pak pack：多一个不匹配的文件。
        g(&["pak", "extract", "SC"]).unwrap();
        std::fs::write(ARCHIVE_UNPACK.under(&w).join("SC").join("stray.bin"), b"x").unwrap();
        assert!(g(&["pak", "pack", "SC"]).is_err());
        assert!(!out.exists());
        assert!(g(&["pak", "extract", "SC", "--only", "nothing.dat"]).is_err());
        // scr import：txt、wk 都没有报错。
        assert!(g(&["scr", "import", "SC"]).is_err());
        assert!(g(&["scr", "import"]).is_err());
        g(&["scr", "export", "SC", "--raw"]).unwrap();
        let txt = Text::Scr.txt().under(&w).join("SC").join("a01.dat.txt");
        let wk = Text::Scr.wk().under(&w).join("SC").join("a01.dat.txt");
        let good = read(&txt);
        // 第一次写回：wk 里没有，从 txt 复制过去；没有改动，不回封。
        g(&["scr", "import", "SC"]).unwrap();
        assert_eq!(read(&wk), good);
        assert!(!out.exists());
        // 改坏 wk 里的文本（没有 .seed）：命令失败、不回封；多一个不匹配的文本也失败。
        std::fs::write(&wk, good.replace(".seed 3A", "")).unwrap();
        assert!(g(&["scr", "import", "SC"]).is_err());
        assert!(!out.exists());
        std::fs::write(&wk, good.replace("black", "white")).unwrap();
        let stray = wk.with_file_name("zzz.dat.txt");
        std::fs::write(&stray, "x").unwrap();
        assert!(g(&["scr", "import", "SC"]).is_err());
        std::fs::remove_file(&stray).unwrap();
        // 改成 GBK 写回：这个游戏只有没改过首字节范围的 exe，“这”会被读错，报错。
        std::fs::write(&wk, good.replace("\u{3042}", "这")).unwrap();
        assert!(g(&["scr", "import", "SC", "--encoding", "gbk"]).is_err());
        std::fs::write(&wk, good.replace("black", "white")).unwrap();
        // 重新导出只覆盖 txt，wk 里改过的不动。
        g(&["scr", "export", "SC", "--raw"]).unwrap();
        assert!(read(&wk).contains("white") && !read(&txt).contains("white"));
        g(&["scr", "import", "SC"]).unwrap();
        assert!(out.join("SC.idx").is_file());
        // msg：原文不匹配、不匹配成员的文本：报错（都在 msg\wk 里）。
        assert!(g(&["msg", "import"]).is_err(), "txt、wk 都没有");
        g(&["msg", "export"]).unwrap();
        let text = read(&Text::Msg.txt().under(&w).join("SC").join("a01.dat.txt"));
        let m = Text::Msg.wk().under(&w).join("SC").join("a01.dat.txt");
        fsx::write(&m, text.replace("◇00000000◇msg◇\u{3042}", "◇00000000◇msg◇別").as_bytes()).unwrap();
        assert!(g(&["msg", "import"]).is_err());
        std::fs::write(&m, &text).unwrap();
        std::fs::write(m.with_file_name("other.dat.txt"), "x").unwrap();
        assert!(g(&["msg", "import"]).is_err());
        assert!(g(&["msg", "export", "PIC"]).is_err(), "不是脚本封包");
        assert!(g(&["msg", "export", "--only", "missing.dat"]).is_err(), "不存在的 --only");
        assert!(g(&["pak", "pack", "PIC"]).is_err(), "PIC 没有解包目录");
        assert!(g(&["pic", "export", "PIC", "--only", "note.bin"]).is_err(), "note.bin 不是可导出图片");
    }

    /// pic：导出 PNG（建好 fix_pre、fix_do、fix_finish、new）→ fix_finish 里放改好的图 → convert 转回 GR 写到 pic\new
    /// （不匹配任何成员的报错，pic\new 不动）→ import 用 pic\new 回封到 archive\out；预览显示 pic\new 里的图。
    #[test]
    fn pic_convert_and_import() {
        use crate::crypt::Keys;
        use vnab_core::browse::{Body, EngineSettings, Loc};
        use vnab_core::engine::Game as _;
        let _ui = crate::UI_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let t = crate::browse::tests::make_game("cmd-pic");
        let dir = &t.0;
        let g = |args: &[&str]| {
            let mut v = vec!["-g".to_owned(), dir.display().to_string()];
            v.extend(args.iter().map(|s| (*s).to_owned()));
            run(&v, &Task::silent())
        };
        let w = dir.join("workplace");
        g(&["pic", "export"]).unwrap();
        let exported = PIC_PNG.under(&w).join("PIC").join("pic.gr.png");
        assert!(exported.is_file() && workplace::PIC_FIX_DO.under(&w).is_dir() && PIC_FIX_FINISH.under(&w).is_dir());
        assert!(g(&["pic", "import"]).is_err(), "pic\\new 是空的");
        assert!(g(&["pic", "convert"]).is_err(), "fix_finish 是空的");
        let (mut rgba, width, height) = png::decode(&fsx::read(&exported).unwrap()).unwrap();
        rgba[0] = 1;
        let fin = PIC_FIX_FINISH.under(&w).join("PIC");
        fsx::write(&fin.join("pic.gr.png"), &png::encode(&rgba, width, height).unwrap()).unwrap();
        fsx::write(&fin.join("typo.png"), &png::encode(&rgba, width, height).unwrap()).unwrap();
        assert!(g(&["pic", "convert"]).is_err());
        assert!(!PIC_NEW.under(&w).join("PIC").exists());
        std::fs::remove_file(fin.join("typo.png")).unwrap();
        g(&["pic", "convert"]).unwrap();
        let new = PIC_NEW.under(&w).join("PIC").join("pic.gr");
        let px = images::image_pixels(&fsx::read(&new).unwrap(), false, &Keys::default().data).unwrap();
        assert_eq!(&px.rgba[..4], &[1, 0, 0, 255]);
        g(&["pic", "import"]).unwrap();
        let out = Archive::open(&ARCHIVE_OUT.under(&w).join("PIC.idx"), &Keys::default().index).unwrap();
        let i = out.find("pic.gr").unwrap();
        assert_eq!(out.read(i).unwrap(), fsx::read(&new).unwrap().as_slice());
        assert_eq!(out.read(out.find("note.bin").unwrap()).unwrap(), &[1, 2, 3]);
        drop(out);
        // 预览：pic\new 里有就显示它。
        let eg = crate::browse::EaglsGame::open(dir).unwrap();
        let s = EngineSettings::new();
        let pics = eg.children(&Loc::Path(dir.join("CG").join("PIC.idx")), &s).unwrap();
        let c = eg.load(&pics[0].loc, &s, &Task::silent()).unwrap();
        let Body::Image(f) = &c.body else { panic!("GR 应当是图片") };
        assert_eq!(&f[0].pixels[..4], &[1, 0, 0, 255]);
        assert!(c.notes.contains(&workplace::localized_note()), "{:?}", c.notes);
    }

    /// 增量回封、pak pack --sync（新增/删除）与 CG 封包内 .png 的完整导出/回转/导入链路。
    #[test]
    fn incremental_repack_sync_and_png_pipeline() {
        use crate::crypt::Keys;
        use crate::pak::{self, Layout};
        use crate::script::Script;
        use vnab_core::browse::{Body, EngineSettings, Loc};
        use vnab_core::engine::Game as _;

        let _ui = crate::UI_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let t = crate::browse::tests::make_game("cmd-inc-png");
        let dir = &t.0;
        let keys = Keys::default();
        // 放两个脚本进 SC.idx，方便测增量回封与 --sync 增删。
        let mk_scr = |body: &[u8]| Script { body: body.to_vec(), tail: [0, 0x3A], labels: None }.build(&keys.data).unwrap();
        pak::create(
            &[("a01.dat".into(), mk_scr(b"$s\r\n&1\"one\"\r\n")), ("a02.dat".into(), mk_scr(b"$s\r\n&1\"two\"\r\n"))],
            Layout::Long,
            10000,
            7,
            &dir.join("Script").join("SC.idx"),
            &keys.index,
        )
        .unwrap();
        // 在 PIC.idx 里同时放 GR 和 PNG。
        let orig_png = png::encode(&[10, 20, 30, 255, 40, 50, 60, 255], 2, 1).unwrap();
        pak::create(
            &[("pic.gr".into(), crate::browse::tests::sample_gr()), ("ui.png".into(), orig_png)],
            Layout::Long,
            10000,
            9,
            &dir.join("CG").join("PIC.idx"),
            &keys.index,
        )
        .unwrap();
        let g = |args: &[&str]| {
            let mut v = vec!["-g".to_owned(), dir.display().to_string()];
            v.extend(args.iter().map(|s| (*s).to_owned()));
            run(&v, &Task::silent())
        };
        let w = dir.join("workplace");

        // 1) .png 全链路：pic export -> 修改 -> pic convert -> pic import -> 预览优先 pic\new。
        g(&["pic", "export", "PIC"]).unwrap();
        let exported_png = PIC_PNG.under(&w).join("PIC").join("ui.png.png");
        assert!(exported_png.is_file());
        let edited_png = png::encode(&[200, 100, 50, 255, 1, 2, 3, 255, 4, 5, 6, 255], 3, 1).unwrap();
        fsx::write(&PIC_FIX_FINISH.under(&w).join("PIC").join("ui.png.png"), &edited_png).unwrap();
        g(&["pic", "convert", "PIC"]).unwrap();
        assert_eq!(fsx::read(&PIC_NEW.under(&w).join("PIC").join("ui.png")).unwrap(), edited_png);
        g(&["pic", "import", "PIC"]).unwrap();
        let out_pic = Archive::open(&ARCHIVE_OUT.under(&w).join("PIC.idx"), &keys.index).unwrap();
        assert_eq!(out_pic.read(out_pic.find("ui.png").unwrap()).unwrap(), edited_png.as_slice());
        drop(out_pic);
        let eg = crate::browse::EaglsGame::open(dir).unwrap();
        let members = eg.children(&Loc::Path(dir.join("CG").join("PIC.idx")), &EngineSettings::new()).unwrap();
        let ui_item = members.iter().find(|i| i.name == "ui.png").unwrap();
        let c = eg.load(&ui_item.loc, &EngineSettings::new(), &Task::silent()).unwrap();
        let Body::Image(frames) = &c.body else { panic!("PNG 应当是图片") };
        assert_eq!((frames[0].width, frames[0].height, &frames[0].pixels[..4]), (3, 1, &[200u8, 100, 50, 255][..]));
        assert!(c.notes.contains(&workplace::localized_note()));

        // 2) 增量回封：先用 scr import 改 a01.dat，再用 pak pack 只改 a02.dat，两者同时保留。
        g(&["scr", "export", "SC", "--raw"]).unwrap();
        let wk_a01 = Text::Scr.wk().under(&w).join("SC").join("a01.dat.txt");
        let txt_a01 = fsx::read_text(&Text::Scr.txt().under(&w).join("SC").join("a01.dat.txt")).unwrap();
        fsx::write(&wk_a01, txt_a01.replace("one", "ONE").as_bytes()).unwrap();
        g(&["scr", "import", "SC"]).unwrap();
        g(&["pak", "extract", "SC"]).unwrap();
        let unpack_sc = ARCHIVE_UNPACK.under(&w).join("SC");
        let new_a02 = mk_scr(b"$s\r\n&1\"TWO\"\r\n");
        fsx::write(&unpack_sc.join("a02.dat"), &new_a02).unwrap();
        g(&["pak", "pack", "SC"]).unwrap();
        let out_sc = Archive::open(&ARCHIVE_OUT.under(&w).join("SC.idx"), &keys.index).unwrap();
        let s1 = Script::parse(out_sc.read(out_sc.find("a01.dat").unwrap()).unwrap(), &keys.data).unwrap();
        let s2 = Script::parse(out_sc.read(out_sc.find("a02.dat").unwrap()).unwrap(), &keys.data).unwrap();
        assert!(String::from_utf8_lossy(&s1.body).contains("ONE"));
        assert!(String::from_utf8_lossy(&s2.body).contains("TWO"));
        drop(out_sc);

        // 3) pak pack --sync：删除 a02.dat 并新增 a03.dat。
        std::fs::remove_file(unpack_sc.join("a02.dat")).unwrap();
        let extra_a03 = mk_scr(b"$s\r\n&1\"THREE\"\r\n");
        fsx::write(&unpack_sc.join("a03.dat"), &extra_a03).unwrap();
        g(&["pak", "pack", "--sync", "SC"]).unwrap();
        let synced = Archive::open(&ARCHIVE_OUT.under(&w).join("SC.idx"), &keys.index).unwrap();
        assert!(synced.find("a01.dat").is_some());
        assert!(synced.find("a02.dat").is_none());
        assert_eq!(synced.read(synced.find("a03.dat").unwrap()).unwrap(), extra_a03.as_slice());
    }
}
