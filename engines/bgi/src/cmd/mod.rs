//! BGI / Ethornell 命令行：`vnab bgi [-g 游戏目录] [-w 工作目录] [-j 线程数] <命令>`。

pub mod help;

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, Result, bail, ensure};
use clap::{Parser, Subcommand};
use rayon::prelude::*;
use vnab_core::Task;
use vnab_core::encoding::Codepage;
use vnab_core::engine::{Ask, Gallery as _, GalleryExport, MenuEntry, Shelf};
use vnab_core::log::{Cat, Group, Line, Pairs, Table, count, path, size};
use vnab_core::workplace::{self, ARCHIVE_OUT, ARCHIVE_UNPACK, AUDIO_NEW, AUDIO_RAW, PIC_FIX_FINISH, PIC_NEW, PIC_PNG, SAVE_OUT, Text};
use vnab_kit::cli::{Common, InfoArchive, InfoArgs, InfoFact, InfoReport, Tool, nothing_written, read_encoding, viewer};
use vnab_kit::incremental::atomic_write;
use vnab_kit::pic::{self, Shape};

use crate::arc;
use crate::audio;
use crate::bm;
use crate::codec::{self, UNWRAP_MANIFEST, UnwrapManifest, UnwrapManifestEntry, wrap_layer};
use crate::data;
use crate::game::{BgiData, MemberKind, classify_unwrapped, probe_archive_media};
use crate::images;
use crate::msg;
use crate::script::{self, ScriptKind, bp, v1};
use crate::viewer::{BgiGallery, MediaCache};

/// BGI 引擎命令行定义。
pub const TOOL: Tool = Tool {
    id: "bgi",
    parser: <Cli as clap::CommandFactory>::command,
    english: help::ENGLISH,
    game: (
        "游戏目录（包含或子目录 Archive/ 中包含 BGI .arc 封包），游戏目录只读不写；默认当前目录",
        "Game directory (containing BGI .arc archives in root or Archive/); read-only, never modified; default: current directory",
    ),
    encodings: (
        "编码：支持 encoding_rs 的全部编码及 UTF-16LE/BE，可写名称、别名或代码页号，如 cp932（= sjis、932）、gbk（= 936）、gb18030、utf-8（= 65001）；auto 默认 cp932",
        "Encodings: all encoding_rs encodings plus UTF-16LE/BE by name, alias or code page number, e.g. cp932 (= sjis, 932), gbk (= 936), gb18030, utf-8 (= 65001); auto defaults to cp932",
    ),
};

#[derive(Parser)]
#[command(about = "vnab bgi —— BGI / Ethornell 引擎资源工具（ARC 封包 / 脚本 / 翻译文本 / CBG 图片 / 动画 / 音频 / 存档 / 数据表）")]
struct Cli {
    #[command(flatten)]
    common: Common,
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// 游戏概览：主程序架构、分辨率、标题、封包格式与成员统计
    Info(InfoArgs),
    /// 封包（.arc）：列成员、解包、回封、新建封包
    #[command(subcommand)]
    Pak(PakCmd),
    /// 脚本（v1 编译脚本 / _bp 紧凑脚本）：反汇编导出、写回、双虚拟机分析
    #[command(subcommand)]
    Scr(ScrCmd),
    /// 翻译文本（◇◆ 双行）：导出、零漂移回注
    #[command(subcommand)]
    Msg(MsgCmd),
    /// 图片（CBG v1 / v2 / MT、原始图、BF_Movie）：导出 PNG、转回、回封、图库、查看器
    #[command(subcommand)]
    Pic(PicCmd),
    /// 音频（BW / HW / OGG / WAV）：导出标准音频、回封
    #[command(subcommand)]
    Audio(AudioCmd),
    /// 全局存档（BGI.gdb）：导出 TOML、回写
    #[command(subcommand)]
    Save(SaveCmd),
    /// 数据表（BSI / ANMDEF / ScenarioDB / StringsDB / BWEF）：导出 TOML、回写
    #[command(subcommand)]
    Data(DataCmd),
}

#[derive(Subcommand)]
enum PakCmd {
    /// 列成员
    List {
        /// 封包名（如 Archive/data01000 或 data01000）或 .arc 路径，可多个；默认全部
        arcs: Vec<String>,
    },
    /// 解包（成员原样）到 <工作目录>\archive\unpack\<封包>\
    Extract {
        /// 封包名（如 Archive/data01000 或 data01000）或 .arc 路径，可多个；默认全部
        arcs: Vec<String>,
        /// 解包时剥离 DSC / BSE / SDC 外层封装并记录 _unwrap.toml 清单
        #[arg(long)]
        unwrap: bool,
        /// 只处理这个成员（成员名，不分大小写），可写多次；默认全部
        #[arg(long, value_name = "成员")]
        only: Vec<String>,
    },
    /// 回封：解包目录里与原成员不同的文件换进去，写到 <工作目录>\archive\out\
    Pack {
        /// 封包名或 .arc 路径，可多个；默认解包目录里有的全部
        arcs: Vec<String>,
        /// 同步成员列表：允许新增解包目录里多出的文件并删除缺少的成员
        #[arg(long)]
        sync: bool,
    },
    /// 从目录从零新建一个 BGI .arc 封包
    Build {
        /// 包含成员文件的源目录
        #[arg(value_name = "目录")]
        dir: PathBuf,
        /// 输出 .arc 封包路径
        #[arg(value_name = "输出")]
        out: PathBuf,
        /// 封包版本（1 = PackFile ARC1，2 = BURIKO ARC20，默认 2）
        #[arg(long, value_name = "版本", default_value_t = 2)]
        version: u8,
    },
}

#[derive(Subcommand)]
enum ScrCmd {
    /// 脚本反汇编导出，写到 <工作目录>\scr\txt\<封包>\<成员>.txt（覆盖）
    Export {
        /// 封包名或 .arc 路径，可多个；默认全部封包里的脚本
        arcs: Vec<String>,
        /// 读取编码（auto 默认 cp932，或任一编码名如 gbk、utf-8）
        #[arg(long, value_name = "编码", default_value = "auto")]
        encoding: String,
        /// 只处理这个成员（成员名，不分大小写），可写多次；默认全部
        #[arg(long, value_name = "成员")]
        only: Vec<String>,
    },
    /// 读 <工作目录>\scr\wk\<封包>\ 里的反汇编文本（没有的先从 scr\txt 复制）回编并回封到 <工作目录>\archive\out\
    Import {
        /// 封包名或 .arc 路径，可多个；默认全部
        arcs: Vec<String>,
        /// 写回编码（默认按文本里 #encoding 标明的编码）
        #[arg(long, value_name = "编码")]
        encoding: Option<String>,
    },
    /// 分析双虚拟机（v1 / ._bp）与扩展操作码（0x400+ / 0xFFxx）注册表与实名
    Vm {
        /// 显示全部已注册的 v1 扩展操作码（含未调用项）
        #[arg(long)]
        all: bool,
    },
}

#[derive(Subcommand)]
enum MsgCmd {
    /// 提取剧本对话、角色名、选项与标题，写到 <工作目录>\msg\txt\<封包>\<成员>.txt（覆盖）
    Export {
        /// 封包名或 .arc 路径，可多个；默认全部封包里的脚本
        arcs: Vec<String>,
        /// 读取编码（auto 默认 cp932，或任一编码名如 gbk、utf-8）
        #[arg(long, value_name = "编码", default_value = "auto")]
        encoding: String,
        /// 只处理这个成员（成员名，不分大小写），可写多次；默认全部
        #[arg(long, value_name = "成员")]
        only: Vec<String>,
    },
    /// 读 <工作目录>\msg\wk\<封包>\ 里的双行译文（没有的先从 msg\txt 复制）零漂移回注并回封到 <工作目录>\archive\out\
    Import {
        /// 封包名或 .arc 路径，可多个；默认全部
        arcs: Vec<String>,
        /// 原脚本的读取编码，默认 cp932
        #[arg(long, value_name = "编码", default_value = "auto")]
        read: String,
        /// 写回编码（默认和读取编码相同）；中文译文常用 gbk 或 utf-8
        #[arg(long, value_name = "编码")]
        encoding: Option<String>,
    },
}

#[derive(Subcommand)]
enum PicCmd {
    /// 导出 PNG 到 <工作目录>\pic\png\<封包>\<成员>.png（覆盖），并建好 fix_pre、fix_do、fix_finish、new
    Export {
        /// 封包名或 .arc 路径，可多个；默认全部封包里的图片
        arcs: Vec<String>,
        /// 只处理这个成员（成员名，不分大小写），可写多次；默认全部
        #[arg(long, value_name = "成员")]
        only: Vec<String>,
    },
    /// 将 <工作目录>\pic\fix_finish\ 里的 PNG 按原格式转回写到 pic\new\<封包>\<成员>
    Convert {
        /// 封包名或 .arc 路径，可多个；默认 fix_finish 里的全部
        arcs: Vec<String>,
        /// 只转这个成员（写成 <封包>/<成员>，不分大小写），可写多次；默认全部
        #[arg(long, value_name = "封包/成员")]
        only: Vec<String>,
    },
    /// 用 <工作目录>\pic\new 里的图替换原成员，回封到 <工作目录>\archive\out\
    Import {
        /// 封包名或 .arc 路径，可多个；默认全部
        arcs: Vec<String>,
    },
    /// 图库：列出官方 CG 鉴赏、角色立绘与背景分组
    Gallery {
        /// 把图库全部条目导出 PNG 到 <工作目录>\gallery\{sprite,cg,other}\
        #[arg(long)]
        render: bool,
    },
    /// 打开图形界面的图库查看器；pic\new 里有的图优先显示汉化图
    Viewer {
        /// 只看原图（忽略 pic\new 里的图）
        #[arg(long)]
        orig: bool,
    },
}

#[derive(Subcommand)]
enum AudioCmd {
    /// 导出标准 OGG / WAV 音频到 <工作目录>\audio\raw\<封包>\（覆盖）
    Export {
        /// 封包名或 .arc 路径，可多个；默认全部封包里的音频
        arcs: Vec<String>,
        /// 只处理这个成员（成员名，不分大小写），可写多次；默认全部
        #[arg(long, value_name = "成员")]
        only: Vec<String>,
    },
    /// 将 <工作目录>\audio\new\<封包>\ 里的 OGG / WAV 按原格式封装并回封到 <工作目录>\archive\out\
    Import {
        /// 封包名或 .arc 路径，可多个；默认 audio\new 里的全部
        arcs: Vec<String>,
    },
}

#[derive(Subcommand)]
enum SaveCmd {
    /// 解开 BGI.gdb 到 <工作目录>\save\txt\<存档>.toml（覆盖）
    Export {
        /// 读取编码（auto 默认 cp932，或任一编码名如 gbk、utf-8）
        #[arg(long, value_name = "编码", default_value = "auto")]
        encoding: String,
        /// 只处理这个存档（文件名，不分大小写），可写多次；默认全部
        #[arg(long, value_name = "存档")]
        only: Vec<String>,
    },
    /// 读 <工作目录>\save\wk\<存档>.toml（没有的先从 save\txt 复制）压回 <工作目录>\save\out\<存档>
    Import {
        /// 写回编码（默认按 TOML 里 encoding 字段标明的编码，缺省为 cp932）
        #[arg(long, value_name = "编码")]
        encoding: Option<String>,
        /// 只处理这个存档（文件名，不分大小写），可写多次；默认全部
        #[arg(long, value_name = "存档")]
        only: Vec<String>,
    },
}

#[derive(Subcommand)]
enum DataCmd {
    /// 将数据表导出为 TOML 到 <工作目录>\data\txt\<封包>\<成员>.toml（覆盖）
    Export {
        /// 封包名或 .arc 路径，可多个；默认全部
        arcs: Vec<String>,
        /// 读取编码（auto 默认 cp932，或任一编码名如 gbk、utf-8）
        #[arg(long, value_name = "编码", default_value = "auto")]
        encoding: String,
        /// 只处理这个成员（成员名，不分大小写），可写多次；默认全部
        #[arg(long, value_name = "成员")]
        only: Vec<String>,
    },
    /// 读 <工作目录>\data\wk\<封包>\ 里的 TOML（没有的先从 data\txt 复制）回编并回封到 <工作目录>\archive\out\
    Import {
        /// 封包名或 .arc 路径，可多个；默认全部
        arcs: Vec<String>,
        /// 写回编码（默认按 TOML 里 encoding 字段标明的编码，缺省为 cp932）
        #[arg(long, value_name = "编码")]
        encoding: Option<String>,
    },
}

/// 执行命令行。
pub fn run(args: &[String], task: &Task) -> Result<()> {
    let Some(Cli { common, cmd }) = TOOL.open::<Cli>(args, task)? else { return Ok(()) };
    let root = match common.game.clone() {
        Some(p) => p,
        None => std::env::current_dir().context(tr!("无法获取当前目录", "cannot get current directory"))?,
    };
    let work_opt = common.work.clone();
    common.run(|| match cmd {
        Cmd::Pic(PicCmd::Viewer { orig }) => viewer(&root, work_opt.as_deref(), orig, task),
        Cmd::Pak(PakCmd::Build { dir, out, version }) => cmd_pak_build(&dir, &out, version, task),
        other => {
            let data = BgiData::open(root, work_opt)?;
            match other {
                Cmd::Info(args) => cmd_info(&data, &args, task),
                Cmd::Pak(PakCmd::List { arcs }) => cmd_pak_list(&data, &arcs, task),
                Cmd::Pak(PakCmd::Extract { arcs, unwrap, only }) => cmd_pak_extract(&data, &arcs, unwrap, &only, task),
                Cmd::Pak(PakCmd::Pack { arcs, sync }) => cmd_pak_pack(&data, &arcs, sync, task),
                Cmd::Scr(ScrCmd::Export { arcs, encoding, only }) => cmd_scr_export(&data, &arcs, &encoding, &only, task),
                Cmd::Scr(ScrCmd::Import { arcs, encoding }) => cmd_scr_import(&data, &arcs, encoding.as_deref(), task),
                Cmd::Scr(ScrCmd::Vm { all }) => cmd_scr_vm(&data, all, task),
                Cmd::Msg(MsgCmd::Export { arcs, encoding, only }) => cmd_msg_export(&data, &arcs, &encoding, &only, task),
                Cmd::Msg(MsgCmd::Import { arcs, read, encoding }) => cmd_msg_import(&data, &arcs, &read, encoding.as_deref(), task),
                Cmd::Pic(PicCmd::Export { arcs, only }) => cmd_pic_export(&data, &arcs, &only, task),
                Cmd::Pic(PicCmd::Convert { arcs, only }) => cmd_pic_convert(&data, &arcs, &only, task),
                Cmd::Pic(PicCmd::Import { arcs }) => cmd_pic_import(&data, &arcs, task),
                Cmd::Pic(PicCmd::Gallery { render }) => cmd_pic_gallery(Arc::new(data), render, task),
                Cmd::Audio(AudioCmd::Export { arcs, only }) => cmd_audio_export(&data, &arcs, &only, task),
                Cmd::Audio(AudioCmd::Import { arcs }) => cmd_audio_import(&data, &arcs, task),
                Cmd::Save(SaveCmd::Export { encoding, only }) => cmd_save_export(&data, &encoding, &only, task),
                Cmd::Save(SaveCmd::Import { encoding, only }) => cmd_save_import(&data, encoding.as_deref(), &only, task),
                Cmd::Data(DataCmd::Export { arcs, encoding, only }) => cmd_data_export(&data, &arcs, &encoding, &only, task),
                Cmd::Data(DataCmd::Import { arcs, encoding }) => cmd_data_import(&data, &arcs, encoding.as_deref(), task),
                Cmd::Pic(PicCmd::Viewer { .. }) | Cmd::Pak(PakCmd::Build { .. }) => Ok(()),
            }
        }
    })
}

pub use vnab_kit::cli::qty;

/// 统计游戏内占主导地位的 `.arc` 封包版本。
fn dominant_version(data: &BgiData) -> Option<arc::Version> {
    let (mut arc1, mut arc2, mut hunex) = (0usize, 0usize, 0usize);
    for (_, a) in &data.archives {
        match a.version {
            arc::Version::Arc1 => arc1 += 1,
            arc::Version::Arc2 => arc2 += 1,
            arc::Version::HunexArc2 => hunex += 1,
        }
    }
    if arc1 == 0 && arc2 == 0 && hunex == 0 {
        return None;
    }
    if arc2 >= hunex && arc2 >= arc1 {
        Some(arc::Version::Arc2)
    } else if hunex >= arc1 {
        Some(arc::Version::HunexArc2)
    } else {
        Some(arc::Version::Arc1)
    }
}

fn vm_summary_pairs(vm: &script::vm::VmProfile) -> (Option<String>, Option<String>) {
    let scr = match (vm.v1_scripts, vm.bp_scripts) {
        (0, 0) => None,
        (v, 0) => Some(format!("v1 {}", qty(v, "脚本", "scripts"))),
        (0, b) => Some(format!("._bp {}", qty(b, "脚本", "scripts"))),
        (v, b) => Some(format!("v1 {} · ._bp {}", qty(v, "脚本", "scripts"), qty(b, "脚本", "scripts"))),
    };
    let mut ext_parts = Vec::new();
    let (v1_reg, v1_used) = (vm.v1_ext_registered(), vm.v1_ext_used());
    if v1_reg > 0 {
        ext_parts.push(trf!("v1 0x400+ 注册 {}（已用 {}）", "v1 0x400+ {} reg ({} used)", count(v1_reg), count(v1_used)));
    } else if v1_used > 0 {
        ext_parts.push(trf!("v1 0x400+ 已用 {}", "v1 0x400+ {} used", count(v1_used)));
    }
    let (bp_reg, bp_used) = (vm.bp_ext_registered(), vm.bp_ext_used());
    if bp_reg > 0 {
        ext_parts.push(trf!("._bp 0xFFxx 注册 {}（已用 {}）", "._bp 0xFFxx {} reg ({} used)", count(bp_reg), count(bp_used)));
    } else if bp_used > 0 {
        ext_parts.push(trf!("._bp 0xFFxx 已用 {}", "._bp 0xFFxx {} used", count(bp_used)));
    }
    let ext = (!ext_parts.is_empty()).then(|| ext_parts.join(" · "));
    (scr, ext)
}

/// 构建封包汇总表（GUI 概览与 CLI `info` 共用）：列序 `封包 | 成员> | [update>] | 大小> | 压缩 | [版本]`。
/// 全无 update 时隐藏 `update` 列；仅同游戏混用多种封包版本时追加 `版本` 列。
fn archives_table(data: &BgiData) -> (Table, usize, usize, usize) {
    let mut rows: Vec<(String, usize, usize, u64, String, &'static str)> = Vec::with_capacity(data.archives.len());
    let mut total_members = 0usize;
    let mut total_updates = 0usize;
    let bases = [data.root.as_path()];
    let first_ver = data.archives.first().map(|(_, a)| a.version);
    let mixed_ver = data.archives.iter().any(|(_, a)| Some(a.version) != first_ver);
    for (ai, (_, arc)) in data.archives.iter().enumerate() {
        let members = arc.entries.len();
        let updated = data.updated_count_for_archive(ai);
        let bytes = std::fs::metadata(&arc.path).map_or(0, |m| m.len());
        let shown = path(&arc.path, &bases);
        let comp = codec::archive_compression_summary(arc);
        total_members += members;
        total_updates += updated;
        rows.push((shown, members, updated, bytes, comp, arc.version.short_label()));
    }
    let any_update = total_updates > 0;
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
    for (shown, members, updated, bytes, comp, ver) in rows {
        let mut r = vec![shown, count(members)];
        if any_update {
            r.push(count(updated));
        }
        r.push(size(bytes));
        r.push(comp);
        if mixed_ver {
            r.push(ver.to_owned());
        }
        table.row(r);
    }
    (table, data.archives.len(), total_members, total_updates)
}

/// 资源浏览器打开游戏时写的分析：含顶栏徽章、悬停技术卡片、精简语义键值对与对齐封包表。
#[must_use]
pub fn analysis(data: &BgiData) -> Vec<(String, String)> {
    analysis_with_media(data, None)
}

/// 浏览器概览与图库共用封包媒体探测结果。
#[must_use]
pub fn analysis_with_media(data: &BgiData, media_cache: Option<&MediaCache>) -> Vec<(String, String)> {
    use vnab_core::log::overview;

    let mut out = Vec::new();
    let arch = data.meta.exe_arch.as_str();
    let badge = if arch.is_empty() { "BGI / Ethornell".to_owned() } else { format!("BGI · {arch}") };
    let title = if arch.is_empty() { "BGI / Ethornell".to_owned() } else { format!("BGI / Ethornell ({arch})") };
    let (table, n_arc, total_members, total_updates) = archives_table(data);
    let vm = script::vm::analyze_with_media(data, media_cache);
    let (vm_scr, vm_ext) = vm_summary_pairs(&vm);

    let mut summary_parts = Vec::new();
    if let Some(ver) = dominant_version(data) {
        summary_parts.push(ver.label().to_owned());
    }
    summary_parts.push(qty(n_arc, "封包", "archives"));
    if total_updates > 0 {
        summary_parts.push(qty(total_updates, "update", "updates"));
    }
    let summary = summary_parts.join(" · ");

    let mut warnings: Vec<String> = Vec::new();
    if data.archives.is_empty() {
        warnings.push(tr!("未发现合法 BGI 封包", "No valid BGI archives found").to_owned());
    }

    // 顶栏引擎徽章悬停卡片：精简紧凑的技术摘要（4–6 行）。
    let mut tip_lines = vec![badge.clone()];
    if !data.meta.title.is_empty() {
        tip_lines.push(trf!("标题：{}", "Title: {}", data.meta.title));
    }
    if let Some((w, h)) = data.meta.screen {
        tip_lines.push(trf!("画面：{w}×{h}", "Resolution: {w}×{h}"));
    }
    tip_lines.push(trf!("封包：{} · {}", "Archives: {} · {}", qty(n_arc, "封包", "archives"), qty(total_members, "成员", "members")));
    if let Some(ref s) = vm_scr {
        tip_lines.push(trf!("脚本：{s}", "Scripts: {s}"));
    }
    if !data.meta.cg_groups.is_empty() {
        tip_lines.push(trf!("鉴赏：{}", "Gallery: {}", qty(data.meta.cg_groups.len(), "组 CG", "CG groups")));
    }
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

    if !data.meta.title.is_empty() {
        overview::push_pair(&mut out, tr!("标题", "Title"), data.meta.title.clone());
    }
    if !data.meta.exe_name.is_empty() {
        let exe = if arch.is_empty() { data.meta.exe_name.clone() } else { format!("{} ({arch})", data.meta.exe_name) };
        overview::push_pair(&mut out, tr!("程序", "Executable"), exe);
    }
    if let Some((w, h)) = data.meta.screen {
        overview::push_pair(&mut out, tr!("画面", "Resolution"), format!("{w}×{h}"));
    }
    if !data.meta.player_names.is_empty() {
        overview::push_pair(&mut out, tr!("人名", "Default names"), data.meta.player_names.join(" · "));
    }
    if !data.meta.cg_groups.is_empty() {
        let cg_vars: usize = data.meta.cg_groups.iter().map(|g| g.members.len()).sum();
        let val = if cg_vars > 0 {
            format!("{} · {}", qty(data.meta.cg_groups.len(), "组 CG", "CG groups"), qty(cg_vars, "差分", "variations"))
        } else {
            qty(data.meta.cg_groups.len(), "组 CG", "CG groups")
        };
        overview::push_pair(&mut out, tr!("鉴赏", "Gallery"), val);
    }
    if let Some(s) = vm_scr {
        overview::push_pair(&mut out, tr!("脚本", "Scripts"), s);
    }
    if let Some(e) = vm_ext {
        overview::push_pair(&mut out, tr!("扩展", "Extensions"), e);
    }
    for w in warnings {
        overview::push_warn_pair(&mut out, tr!("警告", "Warning"), w);
    }
    if !table.is_empty() {
        overview::push_table(&mut out, &table);
    }
    out
}

fn cmd_info(data: &BgiData, args: &InfoArgs, task: &Task) -> Result<()> {
    let vm = script::vm::analyze(data);
    let (vm_scr, vm_ext) = vm_summary_pairs(&vm);
    if args.toml {
        let mut facts = Vec::new();
        if !data.meta.exe_name.is_empty() {
            facts.push(InfoFact::new(tr!("主程序", "Executable"), format!("{} ({})", data.meta.exe_name, data.meta.exe_arch)));
        }
        if let Some((w, h)) = data.meta.screen {
            facts.push(InfoFact::new(tr!("分辨率", "Resolution"), format!("{w}×{h}")).note("ipl._bp"));
        }
        if !data.meta.player_names.is_empty() {
            facts.push(InfoFact::new(tr!("默认主角名", "Default player names"), data.meta.player_names.join(" · ")));
        }
        if !data.meta.cg_groups.is_empty() {
            facts.push(InfoFact::new(tr!("官方 CG 鉴赏分组", "Official CG groups"), count(data.meta.cg_groups.len())).note("setupforgallery"));
        }
        if let Some(s) = vm_scr {
            facts.push(InfoFact::new(tr!("脚本", "Scripts"), s));
        }
        if let Some(e) = vm_ext {
            facts.push(InfoFact::new(tr!("扩展", "Extensions"), e));
        }
        let bases = [data.root.as_path()];
        let mut archives = Vec::with_capacity(data.archives.len());
        for (ai, (_, arc)) in data.archives.iter().enumerate() {
            let len = std::fs::metadata(&arc.path).map_or(0, |m| m.len());
            let mut extra = BTreeMap::new();
            extra.insert("version".to_owned(), arc.version.label().to_owned());
            extra.insert("compression".to_owned(), codec::archive_compression_summary(arc));
            archives.push(InfoArchive {
                path: path(&arc.path, &bases),
                members: arc.entries.len(),
                updated: data.updated_count_for_archive(ai),
                size: len,
                encryption: String::new(),
                extra,
            });
        }
        let report = InfoReport {
            engine: "bgi".to_owned(),
            title: data.meta.title.clone(),
            game_dir: data.root.clone(),
            work_dir: data.work.clone(),
            facts,
            archives,
            warnings: Vec::new(),
            extra_columns: vec![
                ("compression".to_owned(), tr!("压缩", "Compression").to_owned(), false),
                ("version".to_owned(), tr!("版本", "Version").to_owned(), false),
            ],
        };
        return report.emit(args, task);
    }

    let root_name = data.root.file_name().map_or_else(|| data.root.display().to_string(), |n| n.to_string_lossy().into_owned());
    let title = if data.meta.title.is_empty() { root_name.clone() } else { data.meta.title.clone() };
    let mut kv = Pairs::new(title);
    kv.add(tr!("游戏目录", "Game dir"), root_name).full = data.root.display().to_string();
    let work_shown = path(&data.work, &[data.root.as_path()]);
    let work_val = if data.work.exists() { work_shown } else { trf!("{work_shown}（未创建）", "{work_shown} (not created)") };
    kv.add(tr!("工作目录", "Work dir"), work_val).full = data.work.display().to_string();

    let arch = data.meta.exe_arch.as_str();
    let engine_val = match (dominant_version(data), arch.is_empty()) {
        (Some(ver), false) => trf!("BGI / Ethornell · {}（{arch}）", "BGI / Ethornell · {} ({arch})", ver.label()),
        (Some(ver), true) => format!("BGI / Ethornell · {}", ver.label()),
        (None, false) => trf!("BGI / Ethornell（{arch}）", "BGI / Ethornell ({arch})"),
        (None, true) => "BGI / Ethornell".to_owned(),
    };
    kv.add(tr!("引擎", "Engine"), engine_val);
    if !data.meta.exe_name.is_empty() {
        let exe = if arch.is_empty() { data.meta.exe_name.clone() } else { format!("{} ({arch})", data.meta.exe_name) };
        kv.add(tr!("主程序", "Executable"), exe);
    }
    if let Some((w, h)) = data.meta.screen {
        kv.add(tr!("画面", "Resolution"), trf!("{w}×{h}（ipl._bp）", "{w}×{h} (ipl._bp)"));
    }
    if !data.meta.player_names.is_empty() {
        kv.add(tr!("默认人名", "Default names"), data.meta.player_names.join(" · "));
    }
    if !data.meta.cg_groups.is_empty() {
        let cg_vars: usize = data.meta.cg_groups.iter().map(|g| g.members.len()).sum();
        let val = if cg_vars > 0 {
            trf!("{} · {}（setupforgallery）", "{} · {} (setupforgallery)", qty(data.meta.cg_groups.len(), "组", "groups"), qty(cg_vars, "差分", "variations"))
        } else {
            trf!("{}（setupforgallery）", "{} (setupforgallery)", qty(data.meta.cg_groups.len(), "组", "groups"))
        };
        kv.add(tr!("CG 鉴赏", "CG gallery"), val);
    }
    if let Some(s) = vm_scr {
        kv.add(tr!("脚本", "Scripts"), s);
    }
    if let Some(e) = vm_ext {
        kv.add(tr!("扩展", "Extensions"), e);
    }
    task.put(kv);

    let (table, n_arc, total_members, total_updates) = archives_table(data);
    let members_val = if total_updates > 0 {
        trf!("{}（{}）", "{} ({})", qty(total_members, "成员", "members"), qty(total_updates, "update", "updates"))
    } else {
        qty(total_members, "成员", "members")
    };
    if n_arc > 0 {
        let head = Line::info(Cat::Read, qty(n_arc, "封包", "archives")).value(members_val.clone());
        let mut g = Group::new(head).with(table);
        if args.all {
            g = g.all().open();
        }
        task.put(g);
    }
    task.total(Line::ok(Cat::Overview, format!("{} · {members_val}", qty(n_arc, "封包", "archives"))));
    Ok(())
}

fn cmd_scr_vm(data: &BgiData, all: bool, task: &Task) -> Result<()> {
    let vm = script::vm::analyze(data);
    let total_scripts = vm.v1_scripts + vm.bp_scripts;
    let vm_count = usize::from(vm.v1_scripts > 0) + usize::from(vm.bp_scripts > 0);

    let mut vm_tbl = Table::new(&[tr!("虚拟机", "VM"), tr!("脚本>", "Scripts>"), tr!("指令注册>", "Registered>"), tr!("说明", "Details")]);
    if vm.v1_scripts > 0 {
        let range = if vm.v1_table_len > 0 { format!("0x000–0x{:03X}", vm.v1_table_len - 1) } else { "0x000–0x5FF".to_owned() };
        let detail = if vm.v1_imports.is_empty() {
            trf!("scrdrv._bp 分派（{range}）", "scrdrv._bp dispatch ({range})")
        } else {
            trf!("scrdrv._bp 分派（{range} · 导入 {}）", "scrdrv._bp dispatch ({range} · imports {})", vm.v1_imports.join(" / "))
        };
        let reg_str = if vm.v1_registered_total > 0 { count(vm.v1_registered_total) } else { "—".to_owned() };
        vm_tbl.row([tr!("剧本 VM (v1)", "Scenario VM (v1)").to_owned(), count(vm.v1_scripts), reg_str, detail]);
    }
    if vm.bp_scripts > 0 {
        let bp_reg = vm.bp_ext_registered();
        let bp_range = match (vm.bp_ext_ops.first(), vm.bp_ext_ops.last()) {
            (Some(a), Some(b)) if bp_reg > 0 => format!("0x{:04X}–0x{:04X}", a.op, b.op),
            _ => "0xFFxx".to_owned(),
        };
        let detail = if bp_reg > 0 {
            trf!("原生解释器（ipl._bp 引导 · ext_ff_f0 注册 {bp_range}）", "Native interpreter (ipl._bp · ext_ff_f0 registers {bp_range})")
        } else {
            tr!("原生解释器（ipl._bp 引导）", "Native interpreter (ipl._bp boot)").to_owned()
        };
        let reg_str = if bp_reg > 0 { count(bp_reg) } else { "—".to_owned() };
        vm_tbl.row([tr!("紧凑 VM (._bp)", "Compact VM (._bp)").to_owned(), count(vm.bp_scripts), reg_str, detail]);
    }
    let head1 =
        Line::info(Cat::List, tr!("虚拟机", "Virtual machines")).value(format!("{} · {}", qty(vm_count, "组", "VMs"), qty(total_scripts, "脚本", "scripts")));
    task.put(Group::new(head1).all().open().with(vm_tbl));
    if vm.failed_scripts > 0 {
        let failed = vnab_core::log::items(vm.failed_scripts, "个脚本", "scripts");
        task.put(Line::warn(Cat::List, trf!("{failed}解析失败（示例：{}）", "{failed} failed to parse (e.g. {})", vm.failed_samples.join("; "))));
    }

    if !vm.v1_ext_ops.is_empty() {
        let (v1_used, v1_reg) = (vm.v1_ext_used(), vm.v1_ext_registered());
        let shown_ops: Vec<_> = vm.v1_ext_ops.iter().filter(|e| all || e.calls > 0).collect();
        if !shown_ops.is_empty() {
            let mut tbl = Table::new(&[tr!("操作码", "Opcode"), tr!("调用>", "Calls>"), tr!("名称", "Name"), tr!("入口", "Handler")]);
            for e in &shown_ops {
                tbl.row([
                    format!("0x{:03X}", e.op),
                    count(e.calls),
                    e.name.clone().unwrap_or_else(|| "—".to_owned()),
                    e.handler.clone().unwrap_or_else(|| "—".to_owned()),
                ]);
            }
            let max_op = if vm.v1_table_len > 0x400 { vm.v1_table_len - 1 } else { 0x4FF };
            let val = if v1_reg > 0 {
                trf!("已用 {} / 注册 {}", "{} used / {} registered", count(v1_used), count(v1_reg))
            } else {
                trf!("已用 {}", "{} used", count(v1_used))
            };
            let head = Line::info(Cat::List, trf!("v1 扩展指令（0x400–0x{max_op:03X}）", "v1 custom opcodes (0x400-0x{max_op:03X})")).value(val);
            task.put(Group::new(head).all().open().with(tbl));
        }
    }

    if !vm.bp_ext_ops.is_empty() {
        let (bp_used, bp_reg) = (vm.bp_ext_used(), vm.bp_ext_registered());
        let mut tbl = Table::new(&[tr!("操作码", "Opcode"), tr!("调用>", "Calls>"), tr!("绑定脚本", "Script"), tr!("来源封包", "Archive")]);
        for e in &vm.bp_ext_ops {
            tbl.row([
                format!("0x{:04X}", e.op),
                count(e.calls),
                e.script.clone().unwrap_or_else(|| "—".to_owned()),
                e.archive.clone().unwrap_or_else(|| "—".to_owned()),
            ]);
        }
        let range = match (vm.bp_ext_ops.first(), vm.bp_ext_ops.last()) {
            (Some(a), Some(b)) if a.op != b.op => format!("0x{:04X}–0x{:04X}", a.op, b.op),
            (Some(a), _) => format!("0x{:04X}", a.op),
            _ => "0xFFxx".to_owned(),
        };
        let val = if bp_reg > 0 {
            trf!("已用 {} / 注册 {}", "{} used / {} registered", count(bp_used), count(bp_reg))
        } else {
            trf!("已用 {}", "{} used", count(bp_used))
        };
        let head = Line::info(Cat::List, trf!("._bp 扩展指令（{range}）", "._bp custom opcodes ({range})")).value(val);
        task.put(Group::new(head).all().open().with(tbl));
    }

    let ext_reg = vm.v1_ext_registered() + vm.bp_ext_registered();
    let ext_used = vm.v1_ext_used() + vm.bp_ext_used();
    task.total(Line::ok(
        Cat::List,
        trf!(
            "{} · {} · 扩展注册 {}（已用 {}）",
            "{} · {} · {} custom registered ({} used)",
            qty(vm_count, "虚拟机", "VMs"),
            qty(total_scripts, "脚本", "scripts"),
            count(ext_reg),
            count(ext_used)
        ),
    ));
    Ok(())
}

fn cmd_pak_list(data: &BgiData, arcs: &[String], task: &Task) -> Result<()> {
    let indices = data.select_archives(arcs)?;
    let bases = [data.root.as_path()];
    let mut total = 0usize;
    let mut archives = 0usize;
    for ai in indices {
        task.check()?;
        let (_, arc) = &data.archives[ai];
        let media_list = probe_archive_media(arc);
        let mut rows: Vec<[String; 5]> = Vec::with_capacity(arc.entries.len());
        let mut any_update = false;
        for (mi, e) in arc.entries.iter().enumerate() {
            let media = media_list.get(mi).copied().unwrap_or(vnab_core::browse::Media::Binary);
            let mlabel = match media {
                vnab_core::browse::Media::Image => tr!("图片", "Image"),
                vnab_core::browse::Media::Audio => tr!("音频", "Audio"),
                vnab_core::browse::Media::Video => tr!("视频", "Video"),
                vnab_core::browse::Media::Script => tr!("脚本", "Script"),
                vnab_core::browse::Media::Data => tr!("数据", "Data"),
                vnab_core::browse::Media::Text => tr!("文本", "Text"),
                _ => tr!("二进制", "Binary"),
            };
            let comp = codec::member_compression_label(arc.raw_slice(mi).with_context(|| format!("{}/{}", arc.path.display(), e.name))?);
            let occs = data.member_occurrences(&e.name);
            let upd = occs
                .last()
                .filter(|&&(last_ai, last_mi)| last_ai != ai || last_mi != mi)
                .and_then(|&(last_ai, _)| data.archives.get(last_ai))
                .map(|(_, other)| other.path.file_name().map_or_else(|| other.path.display().to_string(), |n| n.to_string_lossy().into_owned()))
                .unwrap_or_default();
            any_update |= !upd.is_empty();
            rows.push([e.name.clone(), size(u64::from(e.size)), mlabel.to_owned(), comp.to_owned(), upd]);
        }
        let mut cols = vec![tr!("成员", "Member"), tr!("大小>", "Size>"), tr!("类型", "Kind"), tr!("压缩", "Compression")];
        if any_update {
            cols.push("update");
        }
        let mut tbl = Table::new(&cols);
        for [name, sz, kind, comp, upd] in rows {
            let mut r = vec![name, sz, kind, comp];
            if any_update {
                r.push(upd);
            }
            tbl.row(r);
        }
        total += arc.entries.len();
        archives += 1;
        let label = trf!("{}（{}）", "{} ({})", path(&arc.path, &bases), arc.version.label());
        let head = Line::info(Cat::List, label).full_path(&arc.path).value(qty(arc.entries.len(), "成员", "members"));
        task.put(Group::new(head).all().open().with(tbl));
    }
    task.total(Line::ok(Cat::List, format!("{} · {}", qty(archives, "封包", "archives"), qty(total, "成员", "members"))));
    Ok(())
}

fn cmd_pak_extract(data: &BgiData, arcs: &[String], unwrap: bool, only: &[String], task: &Task) -> Result<()> {
    let indices = data.select_archives(arcs)?;
    let total: usize = indices.iter().map(|&ai| data.archives[ai].1.entries.iter().filter(|e| wanted(&e.name, only)).count()).sum();
    task.stage(tr!("解包封包", "Extracting archives"), total as u64);
    let out_root = ARCHIVE_UNPACK.under(&data.work);
    let bases = [data.work.as_path(), data.root.as_path()];
    let mut done = 0usize;
    let mut done_arcs = 0usize;

    for ai in indices {
        let (key, arc) = &data.archives[ai];
        let dst_dir = workplace::join_member(&out_root, key)?;
        let manifest_path = dst_dir.join(UNWRAP_MANIFEST);
        let mut manifest_map: BTreeMap<String, UnwrapManifestEntry> = BTreeMap::new();
        if unwrap
            && !only.is_empty()
            && manifest_path.is_file()
            && let Ok(text) = read_utf8(&manifest_path)
            && let Ok(existing) = toml::from_str::<UnwrapManifest>(&text)
        {
            for entry in existing.entries {
                manifest_map.insert(entry.name.replace('\\', "/").to_ascii_lowercase(), entry);
            }
        }
        let mut arc_done = 0usize;
        for (mi, e) in arc.entries.iter().enumerate() {
            if !wanted(&e.name, only) {
                continue;
            }
            task.check()?;
            let label = format!("{key}/{}", e.name);
            let r = task.each(label, || -> Result<Option<codec::Wrapper>> {
                let (bytes, wrap) = if unwrap {
                    let (b, w) = arc.read_unwrapped(mi)?;
                    (b, Some(w))
                } else {
                    (arc.read_raw(mi)?, None)
                };
                let out = workplace::join_member(&dst_dir, &e.name)?;
                vnab_core::fsx::write(&out, &bytes)?;
                Ok(wrap)
            })?;
            if let Some(wrap_opt) = r {
                arc_done += 1;
                if let Some(w) = wrap_opt {
                    let norm = e.name.replace('\\', "/").to_ascii_lowercase();
                    if w.is_none() {
                        manifest_map.remove(&norm);
                    } else {
                        manifest_map.insert(norm, UnwrapManifestEntry { name: e.name.clone(), layers: w.to_manifest_layers() });
                    }
                }
            }
            task.advance(1);
        }
        if unwrap {
            if !manifest_map.is_empty() {
                let manifest = UnwrapManifest { format: "bgi-unwrap-v1".to_owned(), entries: manifest_map.into_values().collect() };
                let text = codec::manifest_to_toml(&manifest)?;
                vnab_core::fsx::write(&manifest_path, text.as_bytes())?;
            } else if only.is_empty() && manifest_path.is_file() {
                let _ = std::fs::remove_file(&manifest_path);
            }
        } else if only.is_empty() && manifest_path.is_file() {
            let _ = std::fs::remove_file(&manifest_path);
        }
        if arc_done > 0 {
            task.put(Line::ok(Cat::Unpack, key.clone()).to(&dst_dir, &bases).value(qty(arc_done, "成员", "members")));
            done += arc_done;
            done_arcs += 1;
        }
    }
    task.end_quiet();
    task.total(Line::ok(Cat::Unpack, format!("{} · {}", qty(done_arcs, "封包", "archives"), qty(done, "成员", "members"))));
    Ok(())
}

fn cmd_pak_pack(data: &BgiData, arcs: &[String], sync: bool, task: &Task) -> Result<()> {
    let unpack_root = ARCHIVE_UNPACK.under(&data.work);
    let indices = if arcs.is_empty() {
        let mut list = Vec::new();
        for (ai, (key, _)) in data.archives.iter().enumerate() {
            if unpack_root.join(key).is_dir() {
                list.push(ai);
            }
        }
        if list.is_empty() {
            bail!("{}", trf!("{} 里没有已解包的封包目录", "{} contains no extracted archive folder", ARCHIVE_UNPACK.rel()));
        }
        list
    } else {
        data.select_archives(arcs)?
    };

    task.stage(tr!("回封封包", "Repacking archives"), indices.len() as u64);
    type StagedPack = (usize, HashMap<String, Vec<u8>>, HashSet<String>, Vec<(String, Vec<u8>)>);
    let mut staged: Vec<StagedPack> = Vec::new();

    for ai in indices {
        task.check()?;
        let (key, arc) = &data.archives[ai];
        let src_dir = workplace::join_member(&unpack_root, key)?;
        if !src_dir.is_dir() {
            task.advance(1);
            continue;
        }
        let manifest_path = src_dir.join(UNWRAP_MANIFEST);
        let unwrap_map = if manifest_path.is_file() {
            match read_utf8(&manifest_path).and_then(|t| codec::manifest_from_toml(&t)) {
                Ok(m) => m,
                Err(e) => {
                    task.item_failed(format!("{key}/{UNWRAP_MANIFEST}"), &e)?;
                    task.advance(1);
                    continue;
                }
            }
        } else {
            HashMap::new()
        };

        let files = workplace::files_under(&src_dir)?;
        let mut replace: HashMap<String, Vec<u8>> = HashMap::new();
        let mut extra: Vec<(String, Vec<u8>)> = Vec::new();
        let mut present: HashSet<String> = HashSet::new();
        for rel in files {
            let name = rel.to_string_lossy().replace('\\', "/");
            if name.eq_ignore_ascii_case(UNWRAP_MANIFEST) {
                continue;
            }
            let norm = name.to_ascii_lowercase();
            present.insert(norm.clone());
            if let Some(mi) = arc.find(&name) {
                let member_name = arc.entries[mi].name.clone();
                let _ = task.each(format!("{key}/{member_name}"), || -> Result<()> {
                    let new_bytes = vnab_core::fsx::read(&src_dir.join(&rel))?;
                    if let Some(wrap) = unwrap_map.get(&norm) {
                        let (orig_unwrapped, _) = arc.read_unwrapped(mi)?;
                        if new_bytes != orig_unwrapped {
                            let rewrapped = wrap_layer(&new_bytes, wrap)?;
                            replace.insert(member_name, rewrapped);
                        }
                    } else {
                        let orig = arc.raw_slice(mi)?;
                        if new_bytes.as_slice() != orig {
                            replace.insert(member_name, new_bytes);
                        }
                    }
                    Ok(())
                })?;
            } else if sync {
                let _ = task.each(format!("{key}/{name}"), || -> Result<()> {
                    let mut new_bytes = vnab_core::fsx::read(&src_dir.join(&rel))?;
                    if let Some(wrap) = unwrap_map.get(&norm) {
                        new_bytes = wrap_layer(&new_bytes, wrap)?;
                    }
                    extra.push((name, new_bytes));
                    Ok(())
                })?;
            } else {
                task.item_failed(format!("{key}/{name}"), &anyhow::anyhow!("{}", tr!("不匹配封包中的任何成员", "matches no member in archive")))?;
            }
        }

        let mut remove: HashSet<String> = HashSet::new();
        if sync {
            for e in &arc.entries {
                let norm = e.name.replace('\\', "/").to_ascii_lowercase();
                if !present.contains(&norm) {
                    remove.insert(e.name.clone());
                }
            }
        }
        if !replace.is_empty() || !remove.is_empty() || !extra.is_empty() {
            staged.push((ai, replace, remove, extra));
        }
        task.advance(1);
    }

    let failed = task.errors().len();
    if failed > 0 {
        task.end_quiet();
        bail!("{}", nothing_written(failed));
    }

    let bases = [data.work.as_path(), data.root.as_path()];
    let mut packed = 0usize;
    let mut touched = 0usize;
    for (ai, replace, remove, extra) in staged {
        let (_, arc) = &data.archives[ai];
        let out_arc = data.archive_out_path(ai)?;
        let ch = arc::repack_incremental(&arc.path, &out_arc, &replace, &remove, &extra)?;
        packed += 1;
        touched += ch;
        let val = if extra.is_empty() && remove.is_empty() {
            trf!("替换 {} / {}", "replaced {} / {}", count(ch), count(arc.entries.len()))
        } else {
            let mut parts = Vec::new();
            if !replace.is_empty() {
                parts.push(trf!("替换 {}", "replaced {}", count(replace.len())));
            }
            if !extra.is_empty() {
                parts.push(trf!("新增 {}", "added {}", count(extra.len())));
            }
            if !remove.is_empty() {
                parts.push(trf!("删除 {}", "deleted {}", count(remove.len())));
            }
            parts.join(" · ")
        };
        task.put(Line::ok(Cat::Pack, path(&arc.path, &[data.root.as_path()])).to(&out_arc, &bases).value(val));
    }
    task.end_quiet();
    task.total(Line::ok(Cat::Pack, trf!("{} · 替换 {}", "{} · {} updated", qty(packed, "封包", "archives"), qty(touched, "成员", "members"))));
    Ok(())
}

fn cmd_pak_build(dir: &Path, out: &Path, version: u8, task: &Task) -> Result<()> {
    ensure!(dir.is_dir(), "{}", trf!("源目录不存在：{}", "source directory does not exist: {}", dir.display()));
    let ver = match version {
        1 => arc::Version::Arc1,
        2 => arc::Version::Arc2,
        _ => bail!("{}", trf!("封包版本只能是 1 或 2，实际为 {version}", "archive version must be 1 or 2, got {version}")),
    };
    let manifest_path = dir.join(UNWRAP_MANIFEST);
    let unwrap_map = if manifest_path.is_file() { codec::manifest_from_toml(&read_utf8(&manifest_path)?)? } else { HashMap::new() };
    let mut files = workplace::files_under(dir)?;
    files.sort();
    let mut owned: Vec<(String, Vec<u8>)> = Vec::new();
    for rel in files {
        let name = rel.to_string_lossy().replace('\\', "/");
        if name.eq_ignore_ascii_case(UNWRAP_MANIFEST) {
            continue;
        }
        let mut bytes = vnab_core::fsx::read(&dir.join(&rel))?;
        if let Some(wrap) = unwrap_map.get(&name.to_ascii_lowercase()) {
            bytes = wrap_layer(&bytes, wrap)?;
        }
        owned.push((name, bytes));
    }
    let refs: Vec<(&str, &[u8])> = owned.iter().map(|(n, b)| (n.as_str(), b.as_slice())).collect();
    arc::pack_new(out, ver, &refs)?;
    task.put(Line::ok(Cat::Pack, trf!("新建封包（{}）", "Built archive ({})", ver.label())).to(out, &[]).value(qty(owned.len(), "成员", "members")));
    task.total(Line::ok(Cat::Pack, format!("{} · {}", qty(1, "封包", "archives"), qty(owned.len(), "成员", "members"))));
    Ok(())
}

fn cmd_scr_export(data: &BgiData, arcs: &[String], encoding: &str, only: &[String], task: &Task) -> Result<()> {
    let cp = read_encoding(encoding)?.unwrap_or(Codepage::Cp932);
    let indices = data.select_archives(arcs)?;
    let out_root = Text::Scr.txt().under(&data.work);
    let mut jobs: Vec<(usize, usize)> = Vec::new();
    for ai in indices {
        let (_, arc) = &data.archives[ai];
        for mi in matched_media_members(arc, only, vnab_core::browse::Media::Script)? {
            jobs.push((ai, mi));
        }
    }

    task.stage(tr!("导出脚本反汇编", "Exporting script disassembly"), jobs.len() as u64);
    let mut per_arc: BTreeMap<usize, usize> = BTreeMap::new();
    let mut done = 0usize;
    for (ai, mi) in jobs {
        task.check()?;
        let (key, arc) = &data.archives[ai];
        let name = &arc.entries[mi].name;
        let label = format!("{key}/{name}");
        let r = task.each(label, || -> Result<bool> {
            let (raw, _) = arc.read_unwrapped(mi)?;
            if script::detect(&raw).is_none() {
                return Ok(false);
            }
            let (_, text) = script::disassemble_to_text(&raw, cp)?;
            let out = workplace::join_member(&workplace::join_member(&out_root, key)?, &format!("{name}.txt"))?;
            vnab_core::fsx::write(&out, text.as_bytes())?;
            Ok(true)
        })?;
        if r == Some(true) {
            done += 1;
            *per_arc.entry(ai).or_default() += 1;
        }
        task.advance(1);
    }
    let bases = [data.work.as_path(), data.root.as_path()];
    for (&ai, &n) in &per_arc {
        let key = &data.archives[ai].0;
        let arc_dir = out_root.join(key);
        task.put(Line::ok(Cat::Export, key.clone()).to(&arc_dir, &bases).value(qty(n, "脚本", "scripts")));
    }
    task.end_quiet();
    task.total(Line::ok(Cat::Export, format!("{} · {}", qty(per_arc.len(), "封包", "archives"), qty(done, "脚本", "scripts"))));
    Ok(())
}

fn cmd_scr_import(data: &BgiData, arcs: &[String], encoding: Option<&str>, task: &Task) -> Result<()> {
    let write_cp = match encoding {
        Some(s) => Some(Codepage::parse(s)?),
        None => None,
    };
    let indices = data.select_archives(arcs)?;
    task.stage(tr!("回编并回封脚本", "Rebuilding and repacking scripts"), indices.len() as u64);
    let mut staged: Vec<(usize, HashMap<String, Vec<u8>>)> = Vec::new();

    for ai in indices {
        task.check()?;
        let (key, arc) = &data.archives[ai];
        let txt_sub = Text::Scr.txt().under(&data.work).join(key);
        let wk_sub = Text::Scr.wk().under(&data.work).join(key);
        if !txt_sub.is_dir() && !wk_sub.is_dir() {
            task.advance(1);
            continue;
        }
        let wk_dir = workplace::wk_dir(&data.work, Text::Scr, Path::new(key), task)?;
        let files = workplace::files_under(&wk_dir)?;
        let mut changes: HashMap<String, Vec<u8>> = HashMap::new();
        for rel in files {
            let rel_s = rel.to_string_lossy().replace('\\', "/");
            let member = rel_s.strip_suffix(".txt").unwrap_or(&rel_s);
            let Some(mi) = arc.find(member) else {
                task.item_failed(format!("{key}/{rel_s}"), &anyhow::anyhow!("{}", tr!("不匹配封包中的任何脚本成员", "matches no script member")))?;
                continue;
            };
            let member_name = arc.entries[mi].name.clone();
            let _ = task.each(format!("{key}/{member_name}"), || -> Result<()> {
                let text = read_utf8(&wk_dir.join(&rel))?;
                let (orig_unwrapped, orig_wrap) = arc.read_unwrapped(mi)?;
                let assembled = match script::detect(&orig_unwrapped) {
                    Some(ScriptKind::CompiledV1) => v1::assemble(&text, write_cp)?,
                    Some(ScriptKind::CompactBp) => bp::assemble(&text, write_cp)?,
                    None => bail!("{}", tr!("原成员不是受支持的 BGI 脚本格式", "original member is not a supported BGI script format")),
                };
                if assembled != orig_unwrapped {
                    changes.insert(member_name, wrap_layer(&assembled, &orig_wrap)?);
                }
                Ok(())
            })?;
        }
        if !changes.is_empty() {
            staged.push((ai, changes));
        }
        task.advance(1);
    }

    let failed = task.errors().len();
    if failed > 0 {
        task.end_quiet();
        bail!("{}", nothing_written(failed));
    }

    let bases = [data.work.as_path(), data.root.as_path()];
    let mut packed = 0usize;
    let mut replaced = 0usize;
    for (ai, changes) in staged {
        let (_, arc) = &data.archives[ai];
        let out_arc = data.archive_out_path(ai)?;
        let ch = arc::repack_incremental(&arc.path, &out_arc, &changes, &HashSet::new(), &[])?;
        packed += 1;
        replaced += ch;
        task.put(Line::ok(Cat::Pack, path(&arc.path, &[data.root.as_path()])).to(&out_arc, &bases).value(trf!(
            "替换 {} / {}",
            "replaced {} / {}",
            count(ch),
            count(arc.entries.len())
        )));
    }
    task.end_quiet();
    task.total(Line::ok(Cat::Import, trf!("{} · 替换 {}", "{} · {} replaced", qty(packed, "封包", "archives"), qty(replaced, "脚本", "scripts"))));
    Ok(())
}

fn cmd_msg_export(data: &BgiData, arcs: &[String], encoding: &str, only: &[String], task: &Task) -> Result<()> {
    let cp = read_encoding(encoding)?.unwrap_or(Codepage::Cp932);
    let indices = data.select_archives(arcs)?;
    let out_root = Text::Msg.txt().under(&data.work);
    let mut jobs: Vec<(usize, usize)> = Vec::new();
    for ai in indices {
        let (_, arc) = &data.archives[ai];
        for mi in matched_media_members(arc, only, vnab_core::browse::Media::Script)? {
            jobs.push((ai, mi));
        }
    }

    task.stage(tr!("导出双行翻译文本", "Exporting two-line translation text"), jobs.len() as u64);
    let mut per_arc: BTreeMap<usize, (usize, usize)> = BTreeMap::new();
    let mut files_out = 0usize;
    let mut total_entries = 0usize;
    for (ai, mi) in jobs {
        task.check()?;
        let (key, arc) = &data.archives[ai];
        let name = &arc.entries[mi].name;
        let label = format!("{key}/{name}");
        let r = task.each(label.clone(), || -> Result<usize> {
            let (raw, _) = arc.read_unwrapped(mi)?;
            if script::detect(&raw) != Some(ScriptKind::CompiledV1) {
                return Ok(0);
            }
            let parsed = v1::parse(&raw, cp)?;
            let entries = msg::extract(&parsed);
            if entries.is_empty() {
                return Ok(0);
            }
            let txt = msg::export_text(&label, &entries);
            let out = workplace::join_member(&workplace::join_member(&out_root, key)?, &format!("{name}.txt"))?;
            vnab_core::fsx::write(&out, txt.as_bytes())?;
            Ok(entries.len())
        })?;
        if let Some(n) = r
            && n > 0
        {
            files_out += 1;
            total_entries += n;
            let entry = per_arc.entry(ai).or_default();
            entry.0 += 1;
            entry.1 += n;
        }
        task.advance(1);
    }
    let bases = [data.work.as_path(), data.root.as_path()];
    for (&ai, &(scripts, entries)) in &per_arc {
        let key = &data.archives[ai].0;
        let arc_dir = out_root.join(key);
        let text = trf!("{key}（{}）", "{key} ({})", qty(scripts, "脚本", "scripts"));
        task.put(Line::ok(Cat::Export, text).to(&arc_dir, &bases).value(counted(entries, "条", "entries")));
    }
    task.end_quiet();
    task.total(Line::ok(
        Cat::Export,
        format!("{} · {} · {}", qty(per_arc.len(), "封包", "archives"), qty(files_out, "脚本", "scripts"), counted(total_entries, "条", "entries")),
    ));
    Ok(())
}

fn cmd_msg_import(data: &BgiData, arcs: &[String], read: &str, encoding: Option<&str>, task: &Task) -> Result<()> {
    let read_cp = read_encoding(read)?.unwrap_or(Codepage::Cp932);
    let write_cp = match encoding {
        Some(s) => Codepage::parse(s)?,
        None => read_cp,
    };
    let indices = data.select_archives(arcs)?;
    task.stage(tr!("零漂移回注译文", "Injecting translations with zero drift"), indices.len() as u64);
    let mut injected_lines = 0usize;
    let mut staged: Vec<(usize, HashMap<String, Vec<u8>>)> = Vec::new();

    for ai in indices {
        task.check()?;
        let (key, arc) = &data.archives[ai];
        let txt_sub = Text::Msg.txt().under(&data.work).join(key);
        let wk_sub = Text::Msg.wk().under(&data.work).join(key);
        if !txt_sub.is_dir() && !wk_sub.is_dir() {
            task.advance(1);
            continue;
        }
        let wk_dir = workplace::wk_dir(&data.work, Text::Msg, Path::new(key), task)?;
        let files = workplace::files_under(&wk_dir)?;
        let mut changes: HashMap<String, Vec<u8>> = HashMap::new();
        for rel in files {
            let rel_s = rel.to_string_lossy().replace('\\', "/");
            let member = rel_s.strip_suffix(".txt").unwrap_or(&rel_s);
            let Some(mi) = arc.find(member) else {
                task.item_failed(format!("{key}/{rel_s}"), &anyhow::anyhow!("{}", tr!("不匹配封包中的任何脚本成员", "matches no script member")))?;
                continue;
            };
            let member_name = arc.entries[mi].name.clone();
            let label = format!("{key}/{member_name}");
            let r = task.each(label.clone(), || -> Result<usize> {
                let txt = read_utf8(&wk_dir.join(&rel))?;
                let (orig_unwrapped, orig_wrap) = arc.read_unwrapped(mi)?;
                let parsed = v1::parse(&orig_unwrapped, read_cp)?;
                let entries = msg::extract(&parsed);
                let (new_bytes, review, changed) = msg::inject(&orig_unwrapped, &entries, &txt, write_cp, &label)?;
                review.report(task);
                if changed > 0 {
                    changes.insert(member_name, wrap_layer(&new_bytes, &orig_wrap)?);
                }
                Ok(changed)
            })?;
            if let Some(n) = r {
                injected_lines += n;
            }
        }
        if !changes.is_empty() {
            staged.push((ai, changes));
        }
        task.advance(1);
    }

    let failed = task.errors().len();
    if failed > 0 {
        task.end_quiet();
        bail!("{}", nothing_written(failed));
    }

    let bases = [data.work.as_path(), data.root.as_path()];
    let mut packed = 0usize;
    let mut replaced = 0usize;
    for (ai, changes) in staged {
        let (_, arc) = &data.archives[ai];
        let out_arc = data.archive_out_path(ai)?;
        let ch = arc::repack_incremental(&arc.path, &out_arc, &changes, &HashSet::new(), &[])?;
        packed += 1;
        replaced += ch;
        task.put(Line::ok(Cat::Pack, path(&arc.path, &[data.root.as_path()])).to(&out_arc, &bases).value(trf!(
            "替换 {} / {}",
            "replaced {} / {}",
            count(ch),
            count(arc.entries.len())
        )));
    }
    task.end_quiet();
    task.total(Line::ok(
        Cat::Import,
        trf!(
            "{} · 替换 {} · {}",
            "{} · {} replaced · {}",
            qty(packed, "封包", "archives"),
            qty(replaced, "脚本", "scripts"),
            counted(injected_lines, "条译文", "entries")
        ),
    ));
    Ok(())
}

fn cmd_pic_export(data: &BgiData, arcs: &[String], only: &[String], task: &Task) -> Result<()> {
    workplace::make_pic_dirs(&data.work)?;
    let indices = data.select_archives(arcs)?;
    let mut jobs: Vec<(usize, usize)> = Vec::new();
    for ai in indices {
        let (_, arc) = &data.archives[ai];
        for mi in matched_media_members(arc, only, vnab_core::browse::Media::Image)? {
            jobs.push((ai, mi));
        }
    }

    task.stage(tr!("导出 PNG 图片", "Exporting PNG images"), jobs.len() as u64);
    let results: Vec<Result<bool>> = jobs
        .par_iter()
        .map(|&(ai, mi)| {
            task.check()?;
            let (key, arc) = &data.archives[ai];
            let name = &arc.entries[mi].name;
            let res = (|| -> Result<bool> {
                let (unwrapped, _) = arc.read_unwrapped(mi)?;
                if bm::is_bm(&unwrapped) {
                    let dir = workplace::pic_png_dir(&data.work, key, name)?;
                    bm::export_to_dir(&unwrapped, &dir)?;
                    return Ok(true);
                }
                if images::probe_unwrapped(&unwrapped).is_none() {
                    return Ok(false);
                }
                let (frame, meta) = images::decode_unwrapped(&unwrapped)?;
                let png_bytes = images::to_png(&frame)?;
                let out = workplace::pic_png(&data.work, key, name)?;
                vnab_core::fsx::write(&out, &png_bytes)?;
                if let Some((ox, oy)) = meta.origin {
                    let meta_text = images::format_origin_meta(ox, oy)?;
                    let meta_out = workplace::join_member(&workplace::join_member(&PIC_PNG.under(&data.work), key)?, &format!("{name}.meta.toml"))?;
                    vnab_core::fsx::write(&meta_out, meta_text.as_bytes())?;
                }
                Ok(true)
            })();
            task.advance(1);
            res.with_context(|| format!("{key}/{name}"))
        })
        .collect();

    let mut per_arc: BTreeMap<usize, usize> = BTreeMap::new();
    let mut done = 0usize;
    for (ai, r) in jobs.iter().map(|&(ai, _)| ai).zip(results) {
        match r {
            Ok(true) => {
                done += 1;
                *per_arc.entry(ai).or_default() += 1;
            }
            Ok(false) => {}
            Err(e) => task.item_failed("pic export", &e)?,
        }
    }
    let out_dir = PIC_PNG.under(&data.work);
    let bases = [data.work.as_path(), data.root.as_path()];
    for (&ai, &n) in &per_arc {
        let key = &data.archives[ai].0;
        let arc_dir = out_dir.join(key);
        task.put(Line::ok(Cat::Export, key.clone()).to(&arc_dir, &bases).value(counted(n, "张图", "images")));
    }
    task.end_quiet();
    task.total(Line::ok(Cat::Export, format!("{} · {}", qty(per_arc.len(), "封包", "archives"), counted(done, "张图", "images"))));
    Ok(())
}

fn sidecar_meta_path(png_path: &Path) -> Option<PathBuf> {
    let fname = png_path.file_name()?.to_string_lossy();
    let stem = if fname.len() >= 4 && fname[fname.len() - 4..].eq_ignore_ascii_case(".png") {
        &fname[..fname.len() - 4]
    } else {
        return None;
    };
    Some(png_path.with_file_name(format!("{stem}.meta.toml")))
}

fn cmd_pic_convert(data: &BgiData, arcs: &[String], only: &[String], task: &Task) -> Result<()> {
    let selected = if arcs.is_empty() { None } else { Some(data.select_archives(arcs)?) };
    let jobs = pic::finished(&data.work, only, |archive| {
        let Some((ai, (_, arc))) = data.archives.iter().enumerate().find(|(_, (k, _))| k.eq_ignore_ascii_case(archive)) else {
            return Ok(None);
        };
        if let Some(ref sel) = selected
            && !sel.contains(&ai)
        {
            return Ok(Some(Vec::new()));
        }
        let finish_dir = PIC_FIX_FINISH.under(&data.work).join(archive);
        let files = workplace::files_under(&finish_dir)?;
        let mut matched: Vec<usize> = Vec::new();
        let mut try_add = |cand: &str| {
            if let Some(mi) = arc.find(cand) {
                matched.push(mi);
            }
        };
        for rel in &files {
            let rel_s = rel.to_string_lossy().replace('\\', "/");
            try_add(&rel_s);
            let low = rel_s.to_ascii_lowercase();
            for suffix in [".meta.toml", ".png", ".psd"] {
                if low.ends_with(suffix) {
                    try_add(&rel_s[..rel_s.len() - suffix.len()]);
                }
            }
            let mut prefix = rel_s.as_str();
            while let Some((parent, _)) = prefix.rsplit_once('/') {
                try_add(parent);
                prefix = parent;
            }
        }
        matched.sort_unstable();
        matched.dedup();
        let list = matched
            .par_iter()
            .map(|&mi| {
                let e = &arc.entries[mi];
                let is_movie = arc.raw_slice(mi).map(|raw| codec::peek_unwrapped_head_64(raw).0.starts_with(bm::BM_MAGIC)).unwrap_or(false);
                (e.name.clone(), if is_movie { Shape::Folder } else { Shape::Single })
            })
            .collect();
        Ok(Some(list))
    })?;

    let conv = pic::convert(
        &data.work,
        &jobs,
        |job| {
            let (_, arc) = data
                .archives
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case(&job.archive))
                .with_context(|| trf!("找不到封包：{}", "archive not found: {}", job.archive))?;
            let mi = arc.find(&job.member).with_context(|| trf!("找不到成员：{}", "member not found: {}", job.member))?;
            let orig_raw = arc.read_raw(mi)?;
            let encoded = if job.shape == Shape::Folder {
                bm::encode_from_dir(&job.path, Some(&orig_raw))?
            } else {
                let png_bytes = vnab_core::fsx::read(&job.path)?;
                let origin_meta = if let Some(meta_p) = sidecar_meta_path(&job.path)
                    && meta_p.is_file()
                {
                    Some(images::parse_origin_meta(&read_utf8(&meta_p)?)?)
                } else {
                    None
                };
                images::encode_matching_original_with_meta(&png_bytes, &orig_raw, origin_meta.as_ref())?
            };
            let same = encoded == orig_raw;
            Ok((encoded, same))
        },
        task,
    )?;
    let bases = [data.work.as_path(), data.root.as_path()];
    task.total(Line::ok(Cat::Import, trf!("转回 {}", "converted {}", counted(conv.outputs.len(), "张图", "images"))).to(&PIC_NEW.under(&data.work), &bases));
    Ok(())
}

fn cmd_pic_import(data: &BgiData, arcs: &[String], task: &Task) -> Result<()> {
    let new_map = pic::new_files(&data.work)?;
    if new_map.is_empty() {
        bail!("{}", pic::nothing_new());
    }
    let selected = if arcs.is_empty() { None } else { Some(data.select_archives(arcs)?) };
    task.stage(tr!("回封图片", "Repacking pictures"), new_map.len() as u64);
    let mut staged: Vec<(usize, HashMap<String, Vec<u8>>)> = Vec::new();

    for (arc_key, files) in new_map {
        task.check()?;
        let Some(ai) = data.archives.iter().position(|(k, _)| k.eq_ignore_ascii_case(&arc_key)) else {
            task.item_failed(arc_key, &anyhow::anyhow!("{}", tr!("游戏中不存在该封包", "archive does not exist in game")))?;
            task.advance(1);
            continue;
        };
        if let Some(ref sel) = selected
            && !sel.contains(&ai)
        {
            task.advance(1);
            continue;
        }
        let (key, arc) = &data.archives[ai];
        let mut changes: HashMap<String, Vec<u8>> = HashMap::new();
        for (member, file_path) in files {
            let Some(mi) = arc.find(&member) else {
                task.item_failed(format!("{key}/{member}"), &anyhow::anyhow!("{}", tr!("不匹配封包中的任何成员", "matches no member in archive")))?;
                continue;
            };
            let member_name = arc.entries[mi].name.clone();
            let _ = task.each(format!("{key}/{member_name}"), || -> Result<()> {
                let bytes = vnab_core::fsx::read(&file_path)?;
                changes.insert(member_name, bytes);
                Ok(())
            })?;
        }
        if !changes.is_empty() {
            staged.push((ai, changes));
        }
        task.advance(1);
    }

    let failed = task.errors().len();
    if failed > 0 {
        task.end_quiet();
        bail!("{}", nothing_written(failed));
    }

    let bases = [data.work.as_path(), data.root.as_path()];
    let mut packed = 0usize;
    let mut replaced = 0usize;
    for (ai, changes) in staged {
        let (_, arc) = &data.archives[ai];
        let out_arc = data.archive_out_path(ai)?;
        let ch = arc::repack_incremental(&arc.path, &out_arc, &changes, &HashSet::new(), &[])?;
        packed += 1;
        replaced += ch;
        task.put(Line::ok(Cat::Pack, path(&arc.path, &[data.root.as_path()])).to(&out_arc, &bases).value(trf!(
            "替换 {} / {}",
            "replaced {} / {}",
            count(ch),
            count(arc.entries.len())
        )));
    }
    task.end_quiet();
    task.total(Line::ok(Cat::Import, trf!("{} · 替换 {}", "{} · {} replaced", qty(packed, "封包", "archives"), counted(replaced, "张图", "images"))));
    Ok(())
}

fn cmd_audio_export(data: &BgiData, arcs: &[String], only: &[String], task: &Task) -> Result<()> {
    let raw_root = AUDIO_RAW.under(&data.work);
    vnab_core::fsx::create_dir(&raw_root)?;
    vnab_core::fsx::create_dir(&AUDIO_NEW.under(&data.work))?;
    let indices = data.select_archives(arcs)?;
    let mut jobs: Vec<(usize, usize)> = Vec::new();
    for ai in indices {
        let (_, arc) = &data.archives[ai];
        for mi in matched_media_members(arc, only, vnab_core::browse::Media::Audio)? {
            jobs.push((ai, mi));
        }
    }

    task.stage(tr!("导出音频", "Exporting audio"), jobs.len() as u64);
    let mut per_arc: BTreeMap<usize, usize> = BTreeMap::new();
    let mut done = 0usize;
    for (ai, mi) in jobs {
        task.check()?;
        let (key, arc) = &data.archives[ai];
        let name = &arc.entries[mi].name;
        let label = format!("{key}/{name}");
        let r = task.each(label, || -> Result<bool> {
            let (unwrapped, _) = arc.read_unwrapped(mi)?;
            let Ok((bytes, ext, _)) = audio::unwrap_to_standard(&unwrapped) else {
                return Ok(false);
            };
            let suffix = format!(".{ext}");
            let out_name = if name.to_ascii_lowercase().ends_with(&suffix) { name.clone() } else { format!("{name}{suffix}") };
            let out = workplace::join_member(&workplace::join_member(&raw_root, key)?, &out_name)?;
            vnab_core::fsx::write(&out, &bytes)?;
            Ok(true)
        })?;
        if r == Some(true) {
            done += 1;
            *per_arc.entry(ai).or_default() += 1;
        }
        task.advance(1);
    }
    let bases = [data.work.as_path(), data.root.as_path()];
    for (&ai, &n) in &per_arc {
        let key = &data.archives[ai].0;
        let arc_dir = raw_root.join(key);
        task.put(Line::ok(Cat::Export, key.clone()).to(&arc_dir, &bases).value(qty(n, "音频", "audio clips")));
    }
    task.end_quiet();
    task.total(Line::ok(Cat::Export, format!("{} · {}", qty(per_arc.len(), "封包", "archives"), qty(done, "音频", "audio clips"))));
    Ok(())
}

fn find_audio_member(arc: &arc::Archive, rel: &str) -> Option<usize> {
    if let Some(mi) = arc.find(rel) {
        return Some(mi);
    }
    let low = rel.to_ascii_lowercase();
    for ext in [".ogg", ".wav", ".bw", ".hw"] {
        if low.ends_with(ext) {
            let stem = &rel[..rel.len() - ext.len()];
            if let Some(mi) = arc.find(stem) {
                return Some(mi);
            }
        }
    }
    None
}

fn cmd_audio_import(data: &BgiData, arcs: &[String], task: &Task) -> Result<()> {
    let new_root = AUDIO_NEW.under(&data.work);
    let indices = if arcs.is_empty() {
        let mut list = Vec::new();
        for (ai, (key, _)) in data.archives.iter().enumerate() {
            if new_root.join(key).is_dir() {
                list.push(ai);
            }
        }
        if list.is_empty() {
            bail!("{}", trf!("{} 里没有待回封的音频目录", "{} contains no audio folder to import", AUDIO_NEW.rel()));
        }
        list
    } else {
        data.select_archives(arcs)?
    };

    task.stage(tr!("回封音频", "Repacking audio"), indices.len() as u64);
    let mut staged: Vec<(usize, HashMap<String, Vec<u8>>)> = Vec::new();
    for ai in indices {
        task.check()?;
        let (key, arc) = &data.archives[ai];
        let src_dir = workplace::join_member(&new_root, key)?;
        if !src_dir.is_dir() {
            task.advance(1);
            continue;
        }
        let files = workplace::files_under(&src_dir)?;
        let mut changes: HashMap<String, Vec<u8>> = HashMap::new();
        for rel in files {
            let rel_s = rel.to_string_lossy().replace('\\', "/");
            let Some(mi) = find_audio_member(arc, &rel_s) else {
                task.item_failed(format!("{key}/{rel_s}"), &anyhow::anyhow!("{}", tr!("不匹配封包中的任何音频成员", "matches no audio member in archive")))?;
                continue;
            };
            let member_name = arc.entries[mi].name.clone();
            let _ = task.each(format!("{key}/{member_name}"), || -> Result<()> {
                let input = vnab_core::fsx::read(&src_dir.join(&rel))?;
                let orig_raw = arc.raw_slice(mi)?;
                let encoded = audio::encode_matching_original(&input, orig_raw)?;
                if encoded.as_slice() != orig_raw {
                    changes.insert(member_name, encoded);
                }
                Ok(())
            })?;
        }
        if !changes.is_empty() {
            staged.push((ai, changes));
        }
        task.advance(1);
    }

    let failed = task.errors().len();
    if failed > 0 {
        task.end_quiet();
        bail!("{}", nothing_written(failed));
    }

    let bases = [data.work.as_path(), data.root.as_path()];
    let mut packed = 0usize;
    let mut replaced = 0usize;
    for (ai, changes) in staged {
        let (_, arc) = &data.archives[ai];
        let out_arc = data.archive_out_path(ai)?;
        let ch = arc::repack_incremental(&arc.path, &out_arc, &changes, &HashSet::new(), &[])?;
        packed += 1;
        replaced += ch;
        task.put(Line::ok(Cat::Pack, path(&arc.path, &[data.root.as_path()])).to(&out_arc, &bases).value(trf!(
            "替换 {} / {}",
            "replaced {} / {}",
            count(ch),
            count(arc.entries.len())
        )));
    }
    task.end_quiet();
    task.total(Line::ok(Cat::Import, trf!("{} · 替换 {}", "{} · {} replaced", qty(packed, "封包", "archives"), qty(replaced, "音频", "audio clips"))));
    Ok(())
}

fn cmd_pic_gallery(data: Arc<BgiData>, render: bool, task: &Task) -> Result<()> {
    let work = data.work.clone();
    let gallery = BgiGallery::build(data, work.clone())?;
    let groups = gallery.index();
    let mut total_shelves = 0usize;
    let mut total_items = 0usize;
    let mut total_vars = 0usize;
    for shelf in Shelf::ALL {
        let mut tbl = Table::new(&[tr!("条目", "Item"), tr!("张数>", "Count>"), tr!("分组", "Group")]);
        let mut count_shelf_items = 0usize;
        let mut count_shelf_vars = 0usize;
        for g in groups.iter().filter(|g| g.shelf == shelf) {
            for it in &g.items {
                let n = it.count.unwrap_or_else(|| gallery.variants(&it.key).len());
                tbl.row([it.label.clone(), count(n), g.name.clone()]);
                total_items += 1;
                total_vars += n;
                count_shelf_items += 1;
                count_shelf_vars += n;
            }
        }
        if count_shelf_vars > 0 {
            total_shelves += 1;
            let val = format!("{} · {}", qty(count_shelf_items, "项", "items"), counted(count_shelf_vars, "张图", "images"));
            task.put(Group::new(Line::info(Cat::List, shelf.title()).value(val)).open().with(tbl));
        }
    }
    if render {
        for shelf in Shelf::ALL {
            let mut pairs = Vec::new();
            for g in groups.iter().filter(|g| g.shelf == shelf) {
                for it in &g.items {
                    for (vk, _) in gallery.variants(&it.key) {
                        pairs.push((it.key.clone(), vk));
                    }
                }
            }
            if !pairs.is_empty() {
                let out = workplace::gallery(shelf).under(&work);
                let _ = gallery.export_with(&pairs, &out, &GalleryExport::default(), task)?;
            }
        }
    }
    task.total(Line::ok(
        Cat::List,
        format!("{} · {} · {}", qty(total_shelves, "分类", "categories"), qty(total_items, "条目", "items"), counted(total_vars, "张图", "images")),
    ));
    Ok(())
}

fn cmd_save_export(data: &BgiData, encoding: &str, only: &[String], task: &Task) -> Result<()> {
    let cp = read_encoding(encoding)?.unwrap_or(Codepage::Cp932);
    let out_root = Text::Save.txt().under(&data.work);
    let targets: Vec<&PathBuf> = data
        .saves
        .iter()
        .filter(|p| {
            let n = p.file_name().map_or_else(String::new, |s| s.to_string_lossy().into_owned());
            wanted(&n, only)
        })
        .collect();
    if targets.is_empty() {
        bail!("{}", tr!("游戏目录中未找到 .gdb 存档文件", "no .gdb save files found in game directory"));
    }
    task.stage(tr!("导出存档", "Exporting saves"), targets.len() as u64);
    let mut done = 0usize;
    for p in targets {
        task.check()?;
        let fname = p.file_name().map_or_else(|| "BGI.gdb".to_owned(), |s| s.to_string_lossy().into_owned());
        let r = task.each(fname.clone(), || -> Result<()> {
            let raw = vnab_core::fsx::read(p)?;
            let toml_text = data::export_to_toml_with(data::DataKind::Gdb, &raw, cp)?;
            let out = workplace::join_member(&out_root, &format!("{fname}.toml"))?;
            vnab_core::fsx::write(&out, toml_text.as_bytes())
        })?;
        done += usize::from(r.is_some());
        task.advance(1);
    }
    let bases = [data.work.as_path(), data.root.as_path()];
    task.end(Line::ok(Cat::Export, qty(done, "存档", "saves")).to(&out_root, &bases));
    Ok(())
}

fn cmd_save_import(data: &BgiData, encoding: Option<&str>, only: &[String], task: &Task) -> Result<()> {
    let write_cp = match encoding {
        Some(s) => Some(Codepage::parse(s)?),
        None => None,
    };
    let out_root = SAVE_OUT.under(&data.work);
    let targets: Vec<&PathBuf> = data
        .saves
        .iter()
        .filter(|p| {
            let n = p.file_name().map_or_else(String::new, |s| s.to_string_lossy().into_owned());
            wanted(&n, only)
        })
        .collect();
    if targets.is_empty() {
        bail!("{}", tr!("游戏目录中未找到 .gdb 存档文件", "no .gdb save files found in game directory"));
    }
    task.stage(tr!("压回存档", "Encoding saves"), targets.len() as u64);
    let mut staged: Vec<(PathBuf, Vec<u8>)> = Vec::new();
    for p in targets {
        task.check()?;
        let fname = p.file_name().map_or_else(|| "BGI.gdb".to_owned(), |s| s.to_string_lossy().into_owned());
        let r = task.each(fname.clone(), || -> Result<(PathBuf, Vec<u8>)> {
            let wk_file = workplace::wk_file(&data.work, Text::Save, Path::new(&format!("{fname}.toml")), task)?;
            let text = read_utf8(&wk_file)?;
            let final_bytes = data::import_from_toml_with(data::DataKind::Gdb, &text, write_cp)?;
            let out = workplace::join_member(&out_root, &fname)?;
            Ok((out, final_bytes))
        })?;
        if let Some(pair) = r {
            staged.push(pair);
        }
        task.advance(1);
    }
    let failed = task.errors().len();
    if failed > 0 {
        task.end_quiet();
        bail!("{}", nothing_written(failed));
    }
    for (out, final_bytes) in &staged {
        atomic_write(out, |tmp| std::fs::write(tmp, final_bytes).with_context(|| tmp.display().to_string()))?;
    }
    let bases = [data.work.as_path(), data.root.as_path()];
    task.end(Line::ok(Cat::Import, qty(staged.len(), "存档", "saves")).to(&out_root, &bases));
    Ok(())
}

fn cmd_data_export(data: &BgiData, arcs: &[String], encoding: &str, only: &[String], task: &Task) -> Result<()> {
    let cp = read_encoding(encoding)?.unwrap_or(Codepage::Cp932);
    let indices = data.select_archives(arcs)?;
    let out_root = Text::Data.txt().under(&data.work);
    let mut per_arc: BTreeMap<usize, usize> = BTreeMap::new();
    let mut done = 0usize;
    task.stage(tr!("导出数据表", "Exporting data tables"), indices.len() as u64);
    for ai in indices {
        task.check()?;
        let (key, arc) = &data.archives[ai];
        for mi in matched_media_members(arc, only, vnab_core::browse::Media::Data)? {
            let e = &arc.entries[mi];
            let r = task.each(format!("{key}/{}", e.name), || -> Result<bool> {
                let (unwrapped, _) = arc.read_unwrapped(mi)?;
                let MemberKind::Data(dk) = classify_unwrapped(&e.name, &unwrapped) else {
                    return Ok(false);
                };
                let toml_text = data::export_to_toml_with(dk, &unwrapped, cp)?;
                let out = workplace::join_member(&workplace::join_member(&out_root, key)?, &format!("{}.toml", e.name))?;
                vnab_core::fsx::write(&out, toml_text.as_bytes())?;
                Ok(true)
            })?;
            if r == Some(true) {
                done += 1;
                *per_arc.entry(ai).or_default() += 1;
            }
        }
        task.advance(1);
    }
    let bases = [data.work.as_path(), data.root.as_path()];
    for (&ai, &n) in &per_arc {
        let key = &data.archives[ai].0;
        let arc_dir = out_root.join(key);
        task.put(Line::ok(Cat::Export, key.clone()).to(&arc_dir, &bases).value(qty(n, "数据表", "data tables")));
    }
    task.end_quiet();
    task.total(Line::ok(Cat::Export, format!("{} · {}", qty(per_arc.len(), "封包", "archives"), qty(done, "数据表", "data tables"))));
    Ok(())
}

fn cmd_data_import(data: &BgiData, arcs: &[String], encoding: Option<&str>, task: &Task) -> Result<()> {
    let write_cp = match encoding {
        Some(s) => Some(Codepage::parse(s)?),
        None => None,
    };
    let indices = data.select_archives(arcs)?;
    task.stage(tr!("回编数据表", "Rebuilding data tables"), indices.len() as u64);
    let mut staged: Vec<(usize, HashMap<String, Vec<u8>>)> = Vec::new();
    for ai in indices {
        task.check()?;
        let (key, arc) = &data.archives[ai];
        let txt_sub = Text::Data.txt().under(&data.work).join(key);
        let wk_sub = Text::Data.wk().under(&data.work).join(key);
        if !txt_sub.is_dir() && !wk_sub.is_dir() {
            task.advance(1);
            continue;
        }
        let wk_dir = workplace::wk_dir(&data.work, Text::Data, Path::new(key), task)?;
        let files = workplace::files_under(&wk_dir)?;
        let mut changes: HashMap<String, Vec<u8>> = HashMap::new();
        for rel in files {
            let rel_s = rel.to_string_lossy().replace('\\', "/");
            let member = rel_s.strip_suffix(".toml").unwrap_or(&rel_s);
            let Some(mi) = arc.find(member) else {
                task.item_failed(format!("{key}/{rel_s}"), &anyhow::anyhow!("{}", tr!("不匹配封包中的任何成员", "matches no member in archive")))?;
                continue;
            };
            let member_name = arc.entries[mi].name.clone();
            let _ = task.each(format!("{key}/{member_name}"), || -> Result<()> {
                let text = read_utf8(&wk_dir.join(&rel))?;
                let (orig_unwrapped, orig_wrap) = arc.read_unwrapped(mi)?;
                let dk = data::detect(&member_name, &orig_unwrapped).context(tr!("无法识别原数据表类型", "cannot detect original data table kind"))?;
                let encoded = data::import_from_toml_with(dk, &text, write_cp)?;
                if encoded != orig_unwrapped {
                    changes.insert(member_name, wrap_layer(&encoded, &orig_wrap)?);
                }
                Ok(())
            })?;
        }
        if !changes.is_empty() {
            staged.push((ai, changes));
        }
        task.advance(1);
    }

    let failed = task.errors().len();
    if failed > 0 {
        task.end_quiet();
        bail!("{}", nothing_written(failed));
    }

    let bases = [data.work.as_path(), data.root.as_path()];
    let mut packed = 0usize;
    let mut replaced = 0usize;
    for (ai, changes) in staged {
        let (_, arc) = &data.archives[ai];
        let out_arc = data.archive_out_path(ai)?;
        let ch = arc::repack_incremental(&arc.path, &out_arc, &changes, &HashSet::new(), &[])?;
        packed += 1;
        replaced += ch;
        task.put(Line::ok(Cat::Pack, path(&arc.path, &[data.root.as_path()])).to(&out_arc, &bases).value(trf!(
            "替换 {} / {}",
            "replaced {} / {}",
            count(ch),
            count(arc.entries.len())
        )));
    }
    task.end_quiet();
    task.total(Line::ok(Cat::Import, trf!("{} · 替换 {}", "{} · {} replaced", qty(packed, "封包", "archives"), qty(replaced, "数据表", "data tables"))));
    Ok(())
}

fn read_utf8(p: &Path) -> Result<String> {
    String::from_utf8(vnab_core::fsx::read(p)?).with_context(|| trf!("{} 不是合法的 UTF-8 文本", "{} is not valid UTF-8 text", p.display()))
}

pub(crate) use vnab_kit::cli::qty as counted;

fn wanted(name: &str, only: &[String]) -> bool {
    only.is_empty() || only.iter().any(|o| o.eq_ignore_ascii_case(name))
}

fn matched_media_members(arc: &arc::Archive, only: &[String], want: vnab_core::browse::Media) -> Result<Vec<usize>> {
    if only.is_empty() {
        let media_list = probe_archive_media(arc);
        return Ok((0..arc.entries.len()).filter(|&mi| media_list.get(mi).copied() == Some(want)).collect());
    }
    let mut indices = Vec::with_capacity(only.len());
    for o in only {
        if let Some(mi) = arc.find(o) {
            indices.push(mi);
        }
    }
    indices.sort_unstable();
    indices.dedup();
    let mut matched = Vec::with_capacity(indices.len());
    for mi in indices {
        let e = &arc.entries[mi];
        let raw = arc.raw_slice(mi).with_context(|| format!("{}/{}", arc.path.display(), e.name))?;
        if crate::game::quick_media("", &e.name, raw, e.size as usize) == want {
            matched.push(mi);
        }
    }
    Ok(matched)
}

/// 交互式菜单条目。
pub fn menu() -> Vec<MenuEntry> {
    let pick_arcs = || Ask::Pick {
        prompt: tr!("选择封包（直接回车 = 全部）", "Choose archives (Enter = all)").to_owned(),
        source: "archives".to_owned(),
        multi: true,
        flag: None,
    };
    let e = |group: &str, title: &str, note: String, args: &[&str]| MenuEntry {
        group: group.to_owned(),
        title: title.to_owned(),
        note,
        args: args.iter().map(|s| (*s).to_owned()).collect(),
        asks: Vec::new(),
    };
    let g_info = tr!("概览", "Overview");
    let g_pak = tr!("封包", "Archives");
    let g_text = tr!("脚本与翻译", "Scripts & translation");
    let g_pic = tr!("图片与图库", "Pictures & gallery");
    let g_audio = tr!("音频", "Audio");
    let g_data = tr!("存档与数据表", "Saves & data");

    vec![
        e(g_info, tr!("游戏信息", "Game info"), String::new(), &["info"]),
        e(g_pak, tr!("列出封包成员", "List archive members"), String::new(), &["pak", "list"]).ask(pick_arcs()),
        e(g_pak, tr!("解包封包", "Extract archives"), format!("→ {}", ARCHIVE_UNPACK.note()), &["pak", "extract"]).ask(pick_arcs()),
        e(g_pak, tr!("回封封包", "Repack archives"), format!("{} → {}", ARCHIVE_UNPACK.note(), ARCHIVE_OUT.note()), &["pak", "pack"]).ask(pick_arcs()),
        e(g_text, tr!("导出脚本反汇编", "Export script disassembly"), format!("→ {}", Text::Scr.txt().note()), &["scr", "export"]).ask(pick_arcs()),
        e(g_text, tr!("回编脚本并回封", "Rebuild and repack scripts"), format!("{} → {}", Text::Scr.wk().note(), ARCHIVE_OUT.note()), &["scr", "import"])
            .ask(pick_arcs()),
        e(g_text, tr!("虚拟机与扩展指令", "VMs & custom opcodes"), String::new(), &["scr", "vm"]),
        e(g_text, tr!("导出双行翻译文本（◇◆）", "Export two-line text (◇◆)"), format!("→ {}", Text::Msg.txt().note()), &["msg", "export"]).ask(pick_arcs()),
        e(
            g_text,
            tr!("零漂移回注译文并回封", "Inject translations and repack"),
            format!("{} → {}", Text::Msg.wk().note(), ARCHIVE_OUT.note()),
            &["msg", "import"],
        )
        .ask(pick_arcs()),
        e(g_pic, tr!("导出 PNG 图片", "Export PNG pictures"), format!("→ {}", PIC_PNG.note()), &["pic", "export"]).ask(pick_arcs()),
        e(g_pic, tr!("修好的 PNG 转回引擎格式", "Convert edited PNGs back"), format!("{} → {}", PIC_FIX_FINISH.note(), PIC_NEW.note()), &["pic", "convert"]),
        e(g_pic, tr!("回封 pic\\new 图片", "Repack pic\\new pictures"), format!("{} → {}", PIC_NEW.note(), ARCHIVE_OUT.note()), &["pic", "import"]),
        e(g_pic, tr!("列出图库分组", "List gallery groups"), String::new(), &["pic", "gallery"]),
        e(g_pic, tr!("打开图库查看器", "Launch gallery viewer"), String::new(), &["pic", "viewer"]),
        e(g_audio, tr!("导出标准音频（OGG / WAV）", "Export standard audio (OGG / WAV)"), format!("→ {}", AUDIO_RAW.note()), &["audio", "export"])
            .ask(pick_arcs()),
        e(g_audio, tr!("回封音频", "Repack audio"), format!("{} → {}", AUDIO_NEW.note(), ARCHIVE_OUT.note()), &["audio", "import"]).ask(pick_arcs()),
        e(g_data, tr!("导出全局存档（BGI.gdb）", "Export global save (BGI.gdb)"), format!("→ {}", Text::Save.txt().note()), &["save", "export"]),
        e(
            g_data,
            tr!("压回全局存档（BGI.gdb）", "Encode global save (BGI.gdb)"),
            format!("{} → {}", Text::Save.wk().note(), SAVE_OUT.note()),
            &["save", "import"],
        ),
        e(g_data, tr!("导出数据表（TOML）", "Export data tables (TOML)"), format!("→ {}", Text::Data.txt().note()), &["data", "export"]).ask(pick_arcs()),
        e(
            g_data,
            tr!("回编数据表并回封", "Rebuild and repack data tables"),
            format!("{} → {}", Text::Data.wk().note(), ARCHIVE_OUT.note()),
            &["data", "import"],
        )
        .ask(pick_arcs()),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn command_line() {
        let _guard = crate::UI_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        vnab_kit::cli::check(&TOOL, menu).unwrap();
    }

    #[test]
    fn cli_unwrap_pack_sync_build_audio_and_atomic_save_import() {
        let tmp = std::env::temp_dir().join(format!("vnab_bgi_cli_e2e_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(tmp.join("Archive")).unwrap();
        let work = tmp.join("workplace");

        // 构造合成游戏封包：含 DSC 封装的 v1 脚本、BSE 封装的 CBG 图片、BF_Movie、BW 音频及两份 .gdb 存档
        let scr_v1 =
            v1::assemble("#v1\n#encoding cp932\n\tpush_string(\"「おはよう」\");\n\tf_PrintMessage();\n\tf_TerminateExecutionOfScript();\n", None).unwrap();
        let dsc_scr = codec::encode_dsc(&scr_v1, None).unwrap();
        let frame = vnab_core::browse::Frame { width: 8, height: 8, channels: 4, pixels: vec![90; 8 * 8 * 4], delay_ms: 0 };
        let cbg = images::encode_cbg_v1(&frame, 32, None).unwrap();
        let bm_raw = bm::encode_frames(std::slice::from_ref(&frame), 24, 32, None).unwrap();
        let wav = audio::wrap_pcm16_wav(&[1, 2, 3, 4, 5, 6, 7, 8], 44100, 2);
        let bw = audio::wrap_pcm_bw(&wav, None).unwrap();

        let arc_path = tmp.join("Archive").join("data01000.arc");
        arc::pack_new(
            &arc_path,
            arc::Version::Arc2,
            &[("main", dsc_scr.as_slice()), ("bg01", cbg.as_slice()), ("op.bm", bm_raw.as_slice()), ("bgm01", bw.as_slice())],
        )
        .unwrap();

        // 在根目录生成两份合法的 GDB 存档
        let gdb_toml = "\
format = \"BURIKO GDB 3.00\"
encoding = \"gbk\"
sdc_wrapped = true
sdc_seed = 776
window_x = 0
window_y = 0
fixed_size = 4
data_size = 4
strings = [\"存档测试\"]
";
        let gdb_bin = data::import_from_toml_with(data::DataKind::Gdb, gdb_toml, Some(Codepage::Gbk)).unwrap();
        std::fs::write(tmp.join("a.gdb"), &gdb_bin).unwrap();
        std::fs::write(tmp.join("b.gdb"), &gdb_bin).unwrap();

        let run_cli = |extra: &[&str]| -> Result<()> {
            let mut args = vec!["-g".to_owned(), tmp.display().to_string(), "-w".to_owned(), work.display().to_string()];
            args.extend(extra.iter().map(|s| (*s).to_owned()));
            run(&args, &Task::silent())
        };

        // 1. pak extract --unwrap 写出 _unwrap.toml；编辑解包后的脚本再回封可无损重封装
        run_cli(&["pak", "extract", "--unwrap", "Archive/data01000"]).unwrap();
        let unpack_dir = ARCHIVE_UNPACK.under(&work).join("data01000");
        assert!(unpack_dir.join(UNWRAP_MANIFEST).is_file());
        let scr_v1_mod =
            v1::assemble("#v1\n#encoding cp932\n\tpush_string(\"「こんばんは」\");\n\tf_PrintMessage();\n\tf_TerminateExecutionOfScript();\n", None).unwrap();
        std::fs::write(unpack_dir.join("main"), &scr_v1_mod).unwrap();
        std::fs::write(unpack_dir.join("extra_member"), b"NEW_MEM").unwrap();
        std::fs::remove_file(unpack_dir.join("op.bm")).unwrap();
        run_cli(&["pak", "pack", "--sync", "data01000"]).unwrap();
        {
            let out_arc = arc::Archive::open(&ARCHIVE_OUT.under(&work).join("Archive").join("data01000.arc")).unwrap();
            assert!(out_arc.find("op.bm").is_none());
            assert_eq!(out_arc.raw_slice(out_arc.find("extra_member").unwrap()).unwrap(), b"NEW_MEM");
            let (unw, w) = out_arc.read_unwrapped(out_arc.find("main").unwrap()).unwrap();
            assert!(!w.is_none());
            assert_eq!(unw, scr_v1_mod);
        }

        // 2. audio export + audio import 增量写入 archive\out，且不丢失 extra_member
        run_cli(&["audio", "export"]).unwrap();
        let exported_wav = AUDIO_RAW.under(&work).join("data01000").join("bgm01.wav");
        assert!(exported_wav.is_file());
        let new_wav = audio::wrap_pcm16_wav(&[9, 8, 7, 6, 5, 4, 3, 2], 44100, 2);
        let audio_new_file = AUDIO_NEW.under(&work).join("data01000").join("bgm01.wav");
        std::fs::create_dir_all(audio_new_file.parent().unwrap()).unwrap();
        std::fs::write(&audio_new_file, &new_wav).unwrap();
        run_cli(&["audio", "import"]).unwrap();
        {
            let out_arc = arc::Archive::open(&ARCHIVE_OUT.under(&work).join("Archive").join("data01000.arc")).unwrap();
            assert_eq!(out_arc.raw_slice(out_arc.find("extra_member").unwrap()).unwrap(), b"NEW_MEM");
            let (audio_unw, _) = out_arc.read_unwrapped(out_arc.find("bgm01").unwrap()).unwrap();
            let (out_wav, _, _) = audio::unwrap_to_standard(&audio_unw).unwrap();
            assert_eq!(out_wav, new_wav);
        }

        // 3. pak build 从目录新建独立 ARC1 封包
        let build_dir = work.join("build_src");
        std::fs::create_dir_all(&build_dir).unwrap();
        std::fs::write(build_dir.join("hello.bin"), b"12345").unwrap();
        let built_arc = work.join("custom.arc");
        run(&["pak".into(), "build".into(), build_dir.display().to_string(), built_arc.display().to_string(), "--version".into(), "1".into()], &Task::silent())
            .unwrap();
        let opened = arc::Archive::open(&built_arc).unwrap();
        assert_eq!(opened.version, arc::Version::Arc1);
        assert_eq!(opened.raw_slice(opened.find("hello.bin").unwrap()).unwrap(), b"12345");

        // 4. save import 严格保证原子性：若 b.gdb.toml 损坏，则 a.gdb 不得写入
        run_cli(&["save", "export", "--encoding", "gbk"]).unwrap();
        let wk_save_dir = Text::Save.wk().under(&work);
        std::fs::create_dir_all(&wk_save_dir).unwrap();
        std::fs::copy(Text::Save.txt().under(&work).join("a.gdb.toml"), wk_save_dir.join("a.gdb.toml")).unwrap();
        std::fs::write(wk_save_dir.join("b.gdb.toml"), "broken = [[[").unwrap();
        assert!(run_cli(&["save", "import"]).is_err());
        assert!(!SAVE_OUT.under(&work).join("a.gdb").exists());

        let _ = std::fs::remove_dir_all(&tmp);
    }
}
