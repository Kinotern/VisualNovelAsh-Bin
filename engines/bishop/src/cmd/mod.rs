//! BISHOP 命令行实现：`vnab bishop [-g 游戏目录] [-w 工作目录] [-j 线程数] <命令>`。

pub mod help;

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context as _, Result, bail, ensure};
use clap::{Parser, Subcommand};
use rayon::prelude::*;
use vnab_core::Task;
use vnab_core::engine::{Ask, Gallery as _, GalleryExport, MenuEntry, Shelf};
use vnab_core::log::{Cat, Group, Line, Pairs, Table, count, hash, path, size, verb};
use vnab_core::workplace::{self, ARCHIVE_OUT, ARCHIVE_UNPACK, AUDIO_RAW, PIC_NEW, PIC_PNG, SAVE_OUT, Text};
use vnab_kit::cli::{Common, InfoArchive, InfoArgs, InfoFact, InfoReport, Tool, nothing_written, viewer};
use vnab_kit::incremental::{atomic_write, base_archive, record_base_stamp};
use vnab_kit::pic::{self, Shape};

use crate::bsa::{self, Archive, Version};
use crate::bsg;
use crate::bsx::BsxScript;
use crate::data::{self, CommonSave, SaveSlot};
use crate::game::{BishopData, VfsSlot, is_save_slot_name};
use crate::msg;
use crate::viewer::BishopGallery;

/// BISHOP 引擎命令行定义。
pub const TOOL: Tool = Tool {
    id: "bishop",
    parser: <Cli as clap::CommandFactory>::command,
    english: help::ENGLISH,
    game: (
        "游戏目录（包含 BISHOP .bsa/.mod 封包或 bsxx.dat），游戏目录只读不写；默认当前目录",
        "Game directory (containing BISHOP .bsa/.mod archives or bsxx.dat); read-only, never modified; default: current directory",
    ),
    encodings: (
        "编码：BSXScript 3.3、bsxx.ini、cg.dat 原生使用 UTF-16LE；BSArc 名称与 bsxx.cfg 使用 CP932；scene.dat 与 define.bsa 成员使用 UTF-8",
        "Encodings: BSXScript 3.3, bsxx.ini and cg.dat natively use UTF-16LE; BSArc names and bsxx.cfg use CP932; scene.dat and define.bsa entries use UTF-8",
    ),
};

#[derive(Parser)]
#[command(about = "vnab bishop —— BISHOP 引擎资源工具（BSArc 封包 / BSG 图像 / BSXScript 3.3 脚本与译文 / CG 鉴赏 / 存档 / 数据表）")]
struct Cli {
    #[command(flatten)]
    common: Common,
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// 游戏概览：主程序特征、标题、分辨率、脚本 MD5、VFS 槽与封包统计
    Info(InfoArgs),
    /// 封包（.bsa / .mod）：列成员、解包、回封、新建封包
    #[command(subcommand)]
    Pak(PakCmd),
    /// 脚本（bsxx.dat）：反汇编导出与校验回写
    #[command(subcommand)]
    Scr(ScrCmd),
    /// 翻译文本（◇◆ 双行）：导出、保持字节码 MD5 不变回注
    #[command(subcommand)]
    Msg(MsgCmd),
    /// 图片（BSS-Graphics / BSS-Composition）：导出 PNG、转回、回封、图库、查看器
    #[command(subcommand)]
    Pic(PicCmd),
    /// 音频（Ogg Vorbis）：导出标准 OGG
    #[command(subcommand)]
    Audio(AudioCmd),
    /// 存档（save/no* 与 common.dat）：导出元数据 TOML、回写存档与缩略图
    #[command(subcommand)]
    Save(SaveCmd),
    /// 配置与鉴赏数据表（bsxx.ini / bsxx.cfg / cg.dat / scene.dat）：导出 TOML
    #[command(subcommand)]
    Data(DataCmd),
}

#[derive(Subcommand)]
enum PakCmd {
    /// 列成员
    List {
        /// 封包名（如 Graphics 或 Graphics.bsa）或 .bsa/.mod 路径，可多个；默认全部
        arcs: Vec<String>,
    },
    /// 解包（保留原始目录树）到 <工作目录>\archive\unpack\<封包>\
    Extract {
        /// 封包名（如 Graphics 或 Graphics.bsa）或 .bsa/.mod 路径，可多个；默认全部
        arcs: Vec<String>,
        /// 只处理这个成员（相对路径，不分大小写），可写多次；默认全部
        #[arg(long, value_name = "成员")]
        only: Vec<String>,
    },
    /// 回封：解包目录里改动的文件替换回封包，写到 <工作目录>\archive\out\
    Pack {
        /// 封包名或 .bsa/.mod 路径，可多个；默认解包目录里有的全部
        arcs: Vec<String>,
        /// 同步成员列表：允许新增解包目录多出的文件并删除缺少的成员
        #[arg(long)]
        sync: bool,
    },
    /// 从目录从零新建一个 BSArc 封包（.bsa / .mod）
    Build {
        /// 包含成员文件的源目录
        #[arg(value_name = "目录")]
        dir: PathBuf,
        /// 输出 .bsa 或 .mod 文件路径
        #[arg(value_name = "路径")]
        out: PathBuf,
        /// 封包格式版本（1 / 2 / 3，默认 3）
        #[arg(long, default_value_t = 3, value_name = "版本")]
        version: u16,
    },
}

#[derive(Subcommand)]
enum ScrCmd {
    /// 反汇编 bsxx.dat 到 <工作目录>\scr\txt\bsxx.txt（覆盖）
    Export,
    /// 校验 <工作目录>\scr\wk\bsxx.txt（或重建字符串池）并写出 <工作目录>\archive\out\bsxx.dat（保持字节码 MD5 不变）
    Import,
}

#[derive(Subcommand)]
enum MsgCmd {
    /// 从 bsxx.dat 导出 ◇◆ 双行译文到 <工作目录>\msg\txt\bsxx\bsxx.txt（覆盖）
    Export,
    /// 读取 <工作目录>\msg\wk\bsxx\bsxx.txt（缺失时从 msg\txt 复制）回注到 <工作目录>\archive\out\bsxx.dat（保持字节码 MD5 不变）
    Import,
}

#[derive(Subcommand)]
enum PicCmd {
    /// 导出 PNG 到 <工作目录>\pic\png\<封包>\<成员>.png（覆盖），并建好 fix_pre、fix_do、fix_finish、new
    Export {
        /// 封包名或 .bsa/.mod 路径，可多个；默认全部含图封包
        arcs: Vec<String>,
        /// 只处理这个成员（相对路径，不分大小写），可写多次；默认全部
        #[arg(long, value_name = "成员")]
        only: Vec<String>,
    },
    /// 将 <工作目录>\pic\fix_finish\ 里的 PNG 按原 BSG 格式转回写到 pic\new\<封包>\<成员>
    Convert {
        /// 封包名或 .bsa/.mod 路径，可多个；默认 fix_finish 里的全部
        arcs: Vec<String>,
        /// 只转这个成员（写成 <封包>/<成员>，不分大小写），可写多次；默认全部
        #[arg(long, value_name = "成员")]
        only: Vec<String>,
    },
    /// 用 <工作目录>\pic\new 里的图替换原成员，回封到 <工作目录>\archive\out\
    Import {
        /// 封包名或 .bsa/.mod 路径，可多个；默认 pic\new 里的全部
        arcs: Vec<String>,
    },
    /// 图库：列出 cg.dat 官方 CG 鉴赏与立绘分组
    Gallery {
        /// 把图库全部条目导出 PNG 到 <工作目录>\gallery\{sprite,cg,other}\
        #[arg(long)]
        export: bool,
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
    /// 导出 OGG 音频到 <工作目录>\audio\raw\<封包>\（覆盖）
    Export {
        /// 封包名或 .bsa/.mod 路径，可多个；默认全部含音频封包
        arcs: Vec<String>,
        /// 只处理这个成员（相对路径，不分大小写），可写多次；默认全部
        #[arg(long, value_name = "成员")]
        only: Vec<String>,
    },
}

#[derive(Subcommand)]
enum SaveCmd {
    /// 导出 save/ 存档元数据 TOML 到 <工作目录>\save\txt\（覆盖）
    Export {
        /// 只处理这个存档（文件名，不分大小写），可写多次；默认全部
        #[arg(long, value_name = "成员")]
        only: Vec<String>,
        /// 同时导出存档 128×96 缩略图 PNG
        #[arg(long)]
        thumb: bool,
    },
    /// 读取 <工作目录>\save\wk\ 里的 TOML（缺失时从 save\txt 复制）及可选缩略图回写到 <工作目录>\save\out\
    Import {
        /// 只处理这个存档（文件名，不分大小写），可写多次；默认全部
        #[arg(long, value_name = "成员")]
        only: Vec<String>,
    },
}

#[derive(Subcommand)]
enum DataCmd {
    /// 导出 bsxx.ini / bsxx.cfg / cg.dat / scene.dat 为 TOML 到 <工作目录>\data\txt\（覆盖）
    Export,
}

/// 命令行主入口。
pub fn run(args: &[String], task: &Task) -> Result<()> {
    let Some(cli) = TOOL.open::<Cli>(args, task)? else { return Ok(()) };
    if let Cmd::Pak(PakCmd::Build { dir, out, version }) = cli.cmd {
        return cli.common.run(|| cmd_pak_build(&dir, &out, version, task));
    }
    let root = match cli.common.game.clone() {
        Some(g) => g,
        None => std::env::current_dir().context(tr!("无法获取当前工作目录", "Cannot determine current directory"))?,
    };
    let work = cli.common.work.clone().unwrap_or_else(|| workplace::default_for(&root));
    let common = cli.common.clone();
    common.run(|| match cli.cmd {
        Cmd::Info(a) => cmd_info(&root, &work, &a, task),
        Cmd::Pak(PakCmd::List { arcs }) => cmd_pak_list(&root, &arcs, task),
        Cmd::Pak(PakCmd::Extract { arcs, only }) => cmd_pak_extract(&root, &work, &arcs, &only, task),
        Cmd::Pak(PakCmd::Pack { arcs, sync }) => cmd_pak_pack(&root, &work, &arcs, sync, task),
        Cmd::Pak(PakCmd::Build { .. }) => Ok(()),
        Cmd::Scr(ScrCmd::Export) => cmd_scr_export(&root, &work, task),
        Cmd::Scr(ScrCmd::Import) => cmd_scr_import(&root, &work, task),
        Cmd::Msg(MsgCmd::Export) => cmd_msg_export(&root, &work, task),
        Cmd::Msg(MsgCmd::Import) => cmd_msg_import(&root, &work, task),
        Cmd::Pic(PicCmd::Export { arcs, only }) => cmd_pic_export(&root, &work, &arcs, &only, task),
        Cmd::Pic(PicCmd::Convert { arcs, only }) => cmd_pic_convert(&root, &work, &arcs, &only, task),
        Cmd::Pic(PicCmd::Import { arcs }) => cmd_pic_import(&root, &work, &arcs, task),
        Cmd::Pic(PicCmd::Gallery { export }) => cmd_pic_gallery(&root, &work, export, task),
        Cmd::Pic(PicCmd::Viewer { orig }) => viewer(&root, cli.common.work.as_deref(), orig, task),
        Cmd::Audio(AudioCmd::Export { arcs, only }) => cmd_audio_export(&root, &work, &arcs, &only, task),
        Cmd::Save(SaveCmd::Export { only, thumb }) => cmd_save_export(&root, &work, &only, thumb, task),
        Cmd::Save(SaveCmd::Import { only }) => cmd_save_import(&root, &work, &only, task),
        Cmd::Data(DataCmd::Export) => cmd_data_export(&root, &work, task),
    })
}

fn resolve_archives(data: &BishopData, specs: &[String]) -> Result<Vec<(String, Arc<Archive>)>> {
    if specs.is_empty() {
        return Ok(data.archives.clone());
    }
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for spec in specs {
        if let Some(idx) = data.find_archive(spec) {
            if seen.insert(idx) {
                out.push(data.archives[idx].clone());
            }
            continue;
        }
        let p = PathBuf::from(spec);
        if p.is_file() {
            let key = p.file_name().map_or_else(|| p.display().to_string(), |n| n.to_string_lossy().into_owned());
            out.push((key, Arc::new(Archive::open(&p)?)));
            continue;
        }
        bail!("{}", trf!("找不到封包：{spec}", "Archive not found: {spec}"));
    }
    Ok(out)
}

pub use vnab_kit::cli::qty;

/// 统计游戏内占主导地位的 `BSArc` 封包版本。
fn dominant_version(data: &BishopData) -> Option<Version> {
    let (mut v1, mut v2, mut v3) = (0usize, 0usize, 0usize);
    for (_, a) in &data.archives {
        match a.version {
            Version::V1 => v1 += 1,
            Version::V2 => v2 += 1,
            Version::V3 => v3 += 1,
        }
    }
    if v1 == 0 && v2 == 0 && v3 == 0 {
        return None;
    }
    if v3 >= v2 && v3 >= v1 {
        Some(Version::V3)
    } else if v2 >= v1 {
        Some(Version::V2)
    } else {
        Some(Version::V1)
    }
}

/// 构建封包汇总表（GUI 概览与 CLI `info` 共用）：列序 `封包 | 成员> | [update>] | 大小> | 压缩 | [版本]`。
///
/// 全无 update 时隐藏 `update` 列；所有封包版本一致时隐藏 `版本` 列。返回 `(表格, 封包数, 成员数, 覆盖数)`。
fn archives_table(data: &BishopData) -> (Table, usize, usize, usize) {
    let mut rows: Vec<(String, usize, usize, u64, String, &'static str)> = Vec::with_capacity(data.archives.len());
    let mut total_members = 0usize;
    let mut total_updates = 0usize;
    let mut versions: HashSet<Version> = HashSet::new();
    let bases = [data.root.as_path()];
    for (i, (_, arc)) in data.archives.iter().enumerate() {
        let members = arc.entries.len();
        let updated = data.updated_count_for_archive(i);
        let shown = path(&arc.path, &bases);
        let comp = bsg::archive_compression_summary(arc);
        total_members += members;
        total_updates += updated;
        versions.insert(arc.version);
        rows.push((shown, members, updated, arc.file_size, comp, arc.version.label()));
    }
    let any_update = total_updates > 0;
    let mixed_ver = versions.len() > 1;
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

/// 格式化脚本概况行：`标签 · 说话人 · 文本 · 明文/XOR 0xFF · MD5`。
fn script_summary_text(data: &BishopData) -> String {
    let mut scr_parts = vec![
        qty(data.meta.bsxx_labels, "标签", "labels"),
        qty(data.meta.bsxx_speakers, "说话人", "speakers"),
        qty(data.meta.bsxx_messages, "文本", "messages"),
        if data.meta.bsxx_obfuscated { "XOR 0xFF".to_owned() } else { tr!("明文", "Plain").to_owned() },
    ];
    if !data.meta.bsxx_code_md5.is_empty() {
        scr_parts.push(format!("MD5 {}", hash(&data.meta.bsxx_code_md5)));
    }
    scr_parts.join(" · ")
}

/// 格式化鉴赏概况行：`页 · 组 CG · 差分 · 回想`。
fn gallery_summary_text(data: &BishopData) -> String {
    let mut gallery_parts = Vec::new();
    if data.meta.cg_groups > 0 {
        if data.meta.cg_pages > 0 {
            gallery_parts.push(qty(data.meta.cg_pages, "页", "pages"));
        }
        gallery_parts.push(qty(data.meta.cg_groups, "组 CG", "CG groups"));
        gallery_parts.push(qty(data.meta.cg_variations, "差分", "variations"));
    }
    if data.meta.scene_replays > 0 {
        gallery_parts.push(qty(data.meta.scene_replays, "回想", "replays"));
    }
    gallery_parts.join(" · ")
}

/// 格式化 VFS 概况行：`槽位统计 · .link 别名`。
fn vfs_summary_text(data: &BishopData) -> String {
    let slot_parts: Vec<String> = VfsSlot::ALL
        .into_iter()
        .filter_map(|s| {
            let n = data.slots[s as usize].len();
            (n > 0).then(|| format!("{} {}", s.name(), count(n)))
        })
        .collect();
    let mut vfs_parts = Vec::new();
    if !slot_parts.is_empty() {
        vfs_parts.push(slot_parts.join(" · "));
    }
    if data.meta.link_count > 0 {
        let link_text = if vnab_core::i18n::zh() {
            format!("{} .link 别名", count(data.meta.link_count))
        } else {
            format!("{} .link {}", count(data.meta.link_count), verb(data.meta.link_count, "alias", "aliases"))
        };
        vfs_parts.push(link_text);
    }
    vfs_parts.join(" · ")
}

/// 格式化主程序展示文本。
fn exe_summary_text(data: &BishopData) -> String {
    if data.meta.exe_arch.is_empty() { data.meta.exe_name.clone() } else { trf!("{}（{}）", "{} ({})", data.meta.exe_name, data.meta.exe_arch) }
}

/// 资源浏览器打开游戏时写的分析：含顶栏徽章、悬停技术卡片、精简语义键值对与对齐封包表。
#[must_use]
pub fn analysis(data: &BishopData) -> Vec<(String, String)> {
    use vnab_core::log::overview;

    let mut out = Vec::new();
    let dominant = dominant_version(data);
    let badge = if data.meta.has_bsxx {
        "BISHOP · BSX 3.3".to_owned()
    } else if let Some(ver) = dominant {
        format!("BISHOP · {}", ver.label())
    } else {
        "BISHOP".to_owned()
    };
    let title = if data.meta.has_bsxx { "BISHOP · BSX 3.3".to_owned() } else { "BISHOP".to_owned() };
    let (table, n_arc, total_members, total_updates) = archives_table(data);

    let mut summary_parts = Vec::new();
    if let Some(ver) = dominant {
        summary_parts.push(ver.label().to_owned());
    }
    summary_parts.push(qty(n_arc, "封包", "archives"));
    if total_updates > 0 {
        summary_parts.push(qty(total_updates, "update", "updates"));
    }
    let summary = summary_parts.join(" · ");

    let mut warnings: Vec<String> = Vec::new();
    if data.bsxx_path.is_some() && !data.meta.has_bsxx {
        warnings.push(tr!("bsxx.dat 存在但无法解析", "bsxx.dat exists but failed to parse").to_owned());
    }
    if data.archives.is_empty() && !data.meta.has_bsxx {
        warnings.push(tr!("未发现合法 BISHOP 封包或 bsxx.dat", "No valid BISHOP archives or bsxx.dat found").to_owned());
    }

    let mut tip_lines = vec![badge.clone()];
    if !data.meta.title.is_empty() {
        tip_lines.push(trf!("标题：{}", "Title: {}", data.meta.title));
    }
    if let Some((w, h)) = data.meta.screen {
        tip_lines.push(trf!("画面：{w}×{h}", "Resolution: {w}×{h}"));
    }
    tip_lines.push(trf!("封包：{} · {}", "Archives: {} · {}", qty(n_arc, "封包", "archives"), qty(total_members, "成员", "members")));
    if data.meta.has_bsxx {
        tip_lines.push(trf!(
            "脚本：{} · {}",
            "Script: {} · {}",
            qty(data.meta.bsxx_labels, "标签", "labels"),
            qty(data.meta.bsxx_messages, "文本", "messages")
        ));
    }
    if data.meta.cg_groups > 0 {
        tip_lines.push(trf!(
            "鉴赏：{} · {}",
            "Gallery: {} · {}",
            qty(data.meta.cg_groups, "组 CG", "CG groups"),
            qty(data.meta.cg_variations, "差分", "variations")
        ));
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
        overview::push_pair(&mut out, tr!("程序", "Executable"), exe_summary_text(data));
    }
    if let Some((w, h)) = data.meta.screen {
        overview::push_pair(&mut out, tr!("画面", "Resolution"), format!("{w}×{h}"));
    }
    if !data.meta.hero_surname.is_empty() || !data.meta.hero_given_name.is_empty() {
        overview::push_pair(&mut out, tr!("人名", "Hero"), format!("{} / {}", data.meta.hero_surname, data.meta.hero_given_name));
    }
    if data.meta.has_bsxx {
        overview::push_pair(&mut out, tr!("脚本", "Script"), script_summary_text(data));
    }
    let gallery_text = gallery_summary_text(data);
    if !gallery_text.is_empty() {
        overview::push_pair(&mut out, tr!("鉴赏", "Gallery"), gallery_text);
    }
    let vfs_text = vfs_summary_text(data);
    if !vfs_text.is_empty() {
        overview::push_pair(&mut out, "VFS", vfs_text);
    }
    for w in warnings {
        overview::push_warn_pair(&mut out, tr!("警告", "Warning"), w);
    }
    if !table.is_empty() {
        overview::push_table(&mut out, &table);
    }
    out
}

fn cmd_info(root: &Path, work: &Path, args: &InfoArgs, task: &Task) -> Result<()> {
    let data = BishopData::open(root.to_path_buf(), Some(task))?;
    let dominant = dominant_version(&data);
    let mut warnings: Vec<String> = Vec::new();
    if data.bsxx_path.is_some() && !data.meta.has_bsxx {
        warnings.push(tr!("bsxx.dat 存在但无法解析", "bsxx.dat exists but failed to parse").to_owned());
    }
    if data.archives.is_empty() && !data.meta.has_bsxx {
        warnings.push(tr!("未发现合法 BISHOP 封包或 bsxx.dat", "No valid BISHOP archives or bsxx.dat found").to_owned());
    }

    if args.toml {
        let mut facts = Vec::new();
        if !data.meta.title.is_empty() {
            facts.push(InfoFact::new(tr!("标题", "Title"), data.meta.title.clone()));
        }
        if !data.meta.exe_name.is_empty() {
            facts.push(InfoFact::new(tr!("主程序", "Executable"), exe_summary_text(&data)));
        }
        if let Some((w, h)) = data.meta.screen {
            facts.push(InfoFact::new(tr!("画面", "Resolution"), format!("{w}×{h}")));
        }
        if !data.meta.hero_surname.is_empty() || !data.meta.hero_given_name.is_empty() {
            facts.push(InfoFact::new(tr!("默认人名", "Hero name"), format!("{} / {}", data.meta.hero_surname, data.meta.hero_given_name)));
        }
        if let Some(ref f) = data.meta.fontface {
            let note = data.meta.eudc_fontface.as_ref().map_or_else(String::new, |e| format!("EUDC: {e}"));
            facts.push(InfoFact::new(tr!("字体", "Font"), f.clone()).note(note));
        }
        if data.meta.has_bsxx {
            facts.push(InfoFact::new(tr!("脚本", "Script"), script_summary_text(&data)).note(format!("MD5 {}", data.meta.bsxx_code_md5)));
        }
        let gallery_text = gallery_summary_text(&data);
        if !gallery_text.is_empty() {
            facts.push(InfoFact::new(tr!("鉴赏", "Gallery"), gallery_text));
        }
        let vfs_text = vfs_summary_text(&data);
        if !vfs_text.is_empty() {
            facts.push(InfoFact::new("VFS", vfs_text));
        }
        let archives: Vec<InfoArchive> = data
            .archives
            .iter()
            .enumerate()
            .map(|(i, (key, arc))| {
                let mut extra = BTreeMap::new();
                extra.insert("compression".into(), bsg::archive_compression_summary(arc));
                extra.insert("version".into(), arc.version.label().to_owned());
                InfoArchive {
                    path: key.clone(),
                    members: arc.entries.len(),
                    updated: data.updated_count_for_archive(i),
                    size: arc.file_size,
                    encryption: String::new(),
                    extra,
                }
            })
            .collect();
        let report = InfoReport {
            engine: "bishop".into(),
            title: data.meta.title.clone(),
            game_dir: root.to_path_buf(),
            work_dir: work.to_path_buf(),
            facts,
            archives,
            extra_columns: vec![("compression".into(), tr!("压缩", "Compression").into(), false), ("version".into(), tr!("版本", "Version").into(), false)],
            warnings,
        };
        return report.emit(args, task);
    }

    let mut engine_parts = vec!["BISHOP".to_owned()];
    if data.meta.has_bsxx {
        engine_parts.push("BSX 3.3".to_owned());
    }
    if let Some(ver) = dominant {
        engine_parts.push(ver.label().to_owned());
    }

    let title = if !data.meta.title.is_empty() {
        data.meta.title.clone()
    } else {
        root.file_name().map_or_else(|| root.display().to_string(), |n| n.to_string_lossy().into_owned())
    };
    let mut kv = Pairs::new(title);
    kv.add(tr!("游戏目录", "Game dir"), root.display().to_string());
    let work_shown = path(work, &[root]);
    let work_val = if work.exists() { work_shown } else { trf!("{work_shown}（未创建）", "{work_shown} (not created)") };
    kv.add(tr!("工作目录", "Work dir"), work_val).full = work.display().to_string();
    kv.add(tr!("引擎", "Engine"), engine_parts.join(" · "));
    if !data.meta.exe_name.is_empty() {
        kv.add(tr!("主程序", "Executable"), exe_summary_text(&data));
    }
    if let Some((w, h)) = data.meta.screen {
        kv.add(tr!("画面", "Resolution"), format!("{w}×{h}"));
    }
    if !data.meta.hero_surname.is_empty() || !data.meta.hero_given_name.is_empty() {
        kv.add(tr!("默认人名", "Hero name"), format!("{} / {}", data.meta.hero_surname, data.meta.hero_given_name));
    }
    if let Some(ref f) = data.meta.fontface {
        let font = match data.meta.eudc_fontface.as_deref() {
            Some(e) if !e.is_empty() => format!("{f} · EUDC {e}"),
            _ => f.clone(),
        };
        kv.add(tr!("字体", "Font"), font);
    }
    if data.meta.has_bsxx {
        kv.add(tr!("脚本", "Script"), script_summary_text(&data));
    }
    let gallery_text = gallery_summary_text(&data);
    if !gallery_text.is_empty() {
        kv.add(tr!("鉴赏", "Gallery"), gallery_text);
    }
    let vfs_text = vfs_summary_text(&data);
    if !vfs_text.is_empty() {
        kv.add("VFS", vfs_text);
    }
    task.put(kv);

    let (table, n_arc, total_members, total_updates) = archives_table(&data);
    let members_val = if total_updates > 0 {
        trf!("{}（{}）", "{} ({})", qty(total_members, "成员", "members"), qty(total_updates, "update", "updates"))
    } else {
        qty(total_members, "成员", "members")
    };
    if !table.is_empty() {
        let mut group = Group::new(Line::info(Cat::Read, qty(n_arc, "封包", "archives")).value(members_val.clone())).with(table);
        if args.all {
            group = group.all().open();
        }
        task.put(group);
    }
    for w in warnings {
        task.put(Line::warn(Cat::Read, w));
    }
    task.total(Line::ok(Cat::Overview, format!("{} · {members_val}", qty(n_arc, "封包", "archives"))));
    Ok(())
}

fn cmd_pak_list(root: &Path, specs: &[String], task: &Task) -> Result<()> {
    let data = BishopData::open(root.to_path_buf(), Some(task))?;
    let targets = resolve_archives(&data, specs)?;
    for (key, arc) in &targets {
        let shadowed = data.find_archive(key).map(|ai| data.shadowed_members_for_archive(ai)).unwrap_or_default();
        let has_update = !shadowed.is_empty();
        let mut cols: Vec<&str> = vec![tr!("成员", "Member"), tr!("偏移>", "Offset>"), tr!("大小>", "Size>"), tr!("压缩", "Compression")];
        if has_update {
            cols.push("update");
        }
        let mut table = Table::new(&cols);
        for (mi, e) in arc.entries.iter().enumerate() {
            let comp = arc.raw_slice(mi).map_or(tr!("无", "None"), bsg::member_compression_label);
            let mut r = vec![e.path.clone(), format!("0x{:X}", e.offset), size(e.size), comp.to_owned()];
            if has_update {
                r.push(shadowed.get(&mi).cloned().unwrap_or_default());
            }
            table.row(r);
        }
        let head = Line::info(Cat::List, trf!("{key}（{}）", "{key} ({})", arc.version.label())).value(qty(arc.entries.len(), "成员", "members"));
        task.put(Group::new(head).all().open().with(table));
    }
    let total: usize = targets.iter().map(|(_, a)| a.entries.len()).sum();
    task.total(Line::ok(Cat::List, format!("{} · {}", qty(targets.len(), "封包", "archives"), qty(total, "成员", "members"))));
    Ok(())
}

fn cmd_pak_extract(root: &Path, work: &Path, specs: &[String], only: &[String], task: &Task) -> Result<()> {
    let data = BishopData::open(root.to_path_buf(), Some(task))?;
    let targets = resolve_archives(&data, specs)?;
    let filter: HashSet<String> = only.iter().map(|s| s.replace('\\', "/").to_ascii_lowercase()).collect();
    let bases = [work, root];

    let total: usize = targets.iter().map(|(_, a)| a.entries.len()).sum();
    task.stage(tr!("解包 BSArc", "Extracting BSArc"), total as u64);

    let mut written = 0usize;
    let mut done_arcs = 0usize;
    for (key, arc) in &targets {
        let dir = ARCHIVE_UNPACK.under(work).join(archive_folder_name(key));
        let results: Vec<bool> = (0..arc.entries.len())
            .into_par_iter()
            .map(|mi| {
                let e = &arc.entries[mi];
                if !filter.is_empty() && !filter.contains(&e.path.to_ascii_lowercase()) {
                    return false;
                }
                let res = task.each(format!("{key}/{}", e.path), || -> Result<bool> {
                    task.check()?;
                    let dest = workplace::join_member(&dir, &e.path)?;
                    let bytes = arc.raw_slice(mi)?;
                    atomic_write(&dest, |tmp| Ok(std::fs::write(tmp, bytes)?))?;
                    Ok(true)
                });
                res.ok().flatten().unwrap_or(false)
            })
            .collect();
        let n = results.into_iter().filter(|&b| b).count();
        if n > 0 {
            done_arcs += 1;
            written += n;
            task.put(Line::ok(Cat::Unpack, key.clone()).to(&dir, &bases).value(qty(n, "成员", "members")));
        }
    }
    task.end_quiet();
    if written == 0 {
        task.total(Line::info(Cat::Unpack, nothing_written(0)));
    } else {
        task.total(Line::ok(Cat::Unpack, format!("{} · {}", qty(done_arcs, "封包", "archives"), qty(written, "成员", "members"))));
    }
    Ok(())
}

fn cmd_pak_pack(root: &Path, work: &Path, specs: &[String], sync: bool, task: &Task) -> Result<()> {
    let data = BishopData::open(root.to_path_buf(), Some(task))?;
    let unpack_root = ARCHIVE_UNPACK.under(work);
    let bases = [work, root];
    let targets = if specs.is_empty() {
        let mut list = Vec::new();
        for (key, arc) in &data.archives {
            if unpack_root.join(archive_folder_name(key)).is_dir() {
                list.push((key.clone(), arc.clone()));
            }
        }
        ensure!(!list.is_empty(), "{}", tr!("解包目录中没有可回封的封包目录", "No extracted archive directories found to repack"));
        list
    } else {
        resolve_archives(&data, specs)?
    };

    let mut written_arcs = 0usize;
    let mut total_replaced = 0usize;
    let mut total_added = 0usize;
    let mut total_deleted = 0usize;
    for (key, orig) in &targets {
        task.check()?;
        let src_dir = unpack_root.join(archive_folder_name(key));
        ensure!(src_dir.is_dir(), "{}", trf!("缺少解包目录：{}", "Missing unpack directory: {}", src_dir.display()));
        let out_path = ARCHIVE_OUT.under(work).join(key);
        let base_path = base_archive(&orig.path, &out_path, |p| Ok(bsa::probe_file(p)?.is_some()))?;
        let base = if base_path == orig.path { orig.clone() } else { Arc::new(Archive::open(&base_path)?) };

        let disk_files = workplace::files_under(&src_dir)?;
        let mut replacements: HashMap<usize, Vec<u8>> = HashMap::new();
        let mut additions_owned: Vec<(String, Vec<u8>)> = Vec::new();
        let mut present: HashSet<usize> = HashSet::new();

        for rel in &disk_files {
            let rel_str = rel.to_string_lossy().replace('\\', "/");
            let full = src_dir.join(rel);
            let bytes = vnab_core::fsx::read(&full)?;
            if let Some(mi) = base.find(&rel_str) {
                present.insert(mi);
                if bytes != base.raw_slice(mi)? {
                    replacements.insert(mi, bytes);
                }
            } else if sync {
                additions_owned.push((rel_str, bytes));
            }
        }

        let mut deletions = HashSet::new();
        if sync {
            for mi in 0..base.entries.len() {
                if !present.contains(&mi) {
                    deletions.insert(mi);
                }
            }
        }

        if replacements.is_empty() && additions_owned.is_empty() && deletions.is_empty() {
            task.put(Line::info(Cat::Pack, key.clone()).value(tr!("无改动，跳过", "No changes, skipped")));
            continue;
        }
        let additions: Vec<(&str, &[u8])> = additions_owned.iter().map(|(k, v)| (k.as_str(), v.as_slice())).collect();
        bsa::repack(&base, &replacements, &additions, &deletions, &out_path)?;
        record_base_stamp(&orig.path, &out_path)?;
        written_arcs += 1;
        total_replaced += replacements.len();
        total_added += additions.len();
        total_deleted += deletions.len();
        let detail = if additions.is_empty() && deletions.is_empty() {
            trf!("替换 {} / {}", "Replaced {} / {}", count(replacements.len()), count(base.entries.len()))
        } else {
            let mut parts = Vec::new();
            if !replacements.is_empty() {
                parts.push(trf!("替换 {}", "Replaced {}", count(replacements.len())));
            }
            if !additions.is_empty() {
                parts.push(trf!("新增 {}", "Added {}", count(additions.len())));
            }
            if !deletions.is_empty() {
                parts.push(trf!("删除 {}", "Deleted {}", count(deletions.len())));
            }
            parts.join(" · ")
        };
        task.put(Line::ok(Cat::Pack, key.clone()).to(&out_path, &bases).value(detail));
    }

    if written_arcs == 0 {
        task.total(Line::info(Cat::Pack, nothing_written(0)));
    } else {
        let mut parts = vec![qty(written_arcs, "封包", "archives")];
        if total_replaced > 0 {
            parts.push(trf!("替换 {}", "{} replaced", qty(total_replaced, "成员", "members")));
        }
        if total_added > 0 {
            parts.push(trf!("新增 {}", "{} added", count(total_added)));
        }
        if total_deleted > 0 {
            parts.push(trf!("删除 {}", "{} deleted", count(total_deleted)));
        }
        task.total(Line::ok(Cat::Pack, parts.join(" · ")));
    }
    Ok(())
}

fn cmd_pak_build(dir: &Path, out: &Path, version: u16, task: &Task) -> Result<()> {
    let ver = Version::from_u16(version)?;
    ensure!(dir.is_dir(), "{}", trf!("源目录不存在：{}", "Source directory does not exist: {}", dir.display()));
    let rels = workplace::files_under(dir)?;
    ensure!(!rels.is_empty(), "{}", tr!("源目录为空，无法构建封包", "Source directory is empty; cannot build archive"));
    let mut owned: Vec<(String, Vec<u8>)> = Vec::with_capacity(rels.len());
    for rel in rels {
        let p = dir.join(&rel);
        owned.push((rel.to_string_lossy().replace('\\', "/"), vnab_core::fsx::read(&p)?));
    }
    let refs: Vec<(&str, &[u8])> = owned.iter().map(|(k, v)| (k.as_str(), v.as_slice())).collect();
    bsa::pack(out, ver, &refs)?;
    task.put(Line::ok(Cat::Pack, trf!("新建封包（{}）", "New archive ({})", ver.label())).to(out, &[]).value(qty(refs.len(), "成员", "members")));
    task.total(Line::ok(Cat::Pack, format!("{} · {}", qty(1, "封包", "archives"), qty(refs.len(), "成员", "members"))));
    Ok(())
}

fn cmd_scr_export(root: &Path, work: &Path, task: &Task) -> Result<()> {
    let bp = root.join("bsxx.dat");
    ensure!(bp.is_file(), "{}", tr!("游戏目录缺少 bsxx.dat", "Game directory has no bsxx.dat"));
    let raw = vnab_core::fsx::read(&bp)?;
    let script = BsxScript::parse(&raw)?;
    let (disasm, rows) = script.format_disasm(None)?;
    let dest = Text::Scr.txt().under(work).join("bsxx.txt");
    atomic_write(&dest, |tmp| Ok(std::fs::write(tmp, disasm.as_bytes())?))?;
    task.put(Line::ok(Cat::Export, "bsxx.dat").to(&dest, &[work, root]).value(qty(rows.len(), "指令", "instructions")));
    task.total(Line::ok(Cat::Export, format!("bsxx.dat · {}", qty(rows.len(), "指令", "instructions"))));
    Ok(())
}

fn cmd_scr_import(root: &Path, work: &Path, task: &Task) -> Result<()> {
    let bp = root.join("bsxx.dat");
    ensure!(bp.is_file(), "{}", tr!("游戏目录缺少 bsxx.dat", "Game directory has no bsxx.dat"));
    let wk_file = workplace::wk_file(work, Text::Scr, Path::new("bsxx.txt"), task)?;
    let text = vnab_core::fsx::read_text(&wk_file)?;
    ensure!(
        text.lines().any(|l| l.starts_with("#! BSXScript 3.3") || l.starts_with("# BSXScript 3.3")),
        "{}",
        tr!("bsxx.txt 缺少 BSXScript 3.3 反汇编头", "bsxx.txt missing BSXScript 3.3 disassembly header")
    );
    let raw = vnab_core::fsx::read(&bp)?;
    let script = BsxScript::parse(&raw)?;
    let orig_md5 = script.code_md5();
    let rebuilt = script.rebuild_strings(&script.speakers, &script.messages)?;
    let dest = ARCHIVE_OUT.under(work).join("bsxx.dat");
    atomic_write(&dest, |tmp| Ok(std::fs::write(tmp, &rebuilt)?))?;
    task.put(Line::ok(Cat::Build, "bsxx.dat").to(&dest, &[work, root]).value(format!("MD5 {}", hash(&orig_md5))));
    task.total(Line::ok(Cat::Build, format!("bsxx.dat · MD5 {}", hash(&orig_md5))));
    Ok(())
}

fn cmd_msg_export(root: &Path, work: &Path, task: &Task) -> Result<()> {
    let bp = root.join("bsxx.dat");
    ensure!(bp.is_file(), "{}", tr!("游戏目录缺少 bsxx.dat", "Game directory has no bsxx.dat"));
    let raw = vnab_core::fsx::read(&bp)?;
    let script = BsxScript::parse(&raw)?;
    let text = msg::export_bsxx(&script)?;
    let dest = Text::Msg.txt().under(work).join("bsxx").join("bsxx.txt");
    atomic_write(&dest, |tmp| Ok(std::fs::write(tmp, text.as_bytes())?))?;
    let total_entries = script.speakers.len() + script.messages.len();
    task.put(Line::ok(Cat::Export, "bsxx.dat").to(&dest, &[work, root]).value(qty(total_entries, "条", "entries")));
    task.total(Line::ok(Cat::Export, trf!("{}（{}）", "{} ({})", qty(total_entries, "条", "entries"), qty(script.speakers.len(), "说话人", "speakers"))));
    Ok(())
}

fn cmd_msg_import(root: &Path, work: &Path, task: &Task) -> Result<()> {
    let bp = root.join("bsxx.dat");
    ensure!(bp.is_file(), "{}", tr!("游戏目录缺少 bsxx.dat", "Game directory has no bsxx.dat"));
    let wk_file = workplace::wk_file(work, Text::Msg, Path::new("bsxx/bsxx.txt"), task)?;
    let pairs_text = vnab_core::fsx::read_text(&wk_file)?;
    let raw = vnab_core::fsx::read(&bp)?;
    let script = BsxScript::parse(&raw)?;
    let orig_md5 = script.code_md5();
    let (rebuilt, review, changed) = msg::import_bsxx(&script, &pairs_text, "bsxx.dat")?;
    review.report(task);

    let dest = ARCHIVE_OUT.under(work).join("bsxx.dat");
    atomic_write(&dest, |tmp| Ok(std::fs::write(tmp, &rebuilt)?))?;

    task.put(Line::ok(Cat::Import, "bsxx.dat").to(&dest, &[work, root]).value(trf!(
        "写回 {} · MD5 {}",
        "{} updated · MD5 {}",
        qty(changed, "条译文", "entries"),
        hash(&orig_md5)
    )));
    task.total(Line::ok(Cat::Import, format!("bsxx.dat · {}", qty(changed, "条译文", "entries"))));
    Ok(())
}

fn cmd_pic_export(root: &Path, work: &Path, specs: &[String], only: &[String], task: &Task) -> Result<()> {
    let data = BishopData::open(root.to_path_buf(), Some(task))?;
    workplace::make_pic_dirs(work)?;
    let targets = resolve_archives(&data, specs)?;
    let filter: HashSet<String> = only.iter().map(|s| s.replace('\\', "/").to_ascii_lowercase()).collect();
    let bases = [work, root];

    let mut jobs: Vec<(usize, String, Arc<Archive>, usize)> = Vec::new();
    for (ti, (key, arc)) in targets.iter().enumerate() {
        for (mi, e) in arc.entries.iter().enumerate() {
            if !filter.is_empty() && !filter.contains(&e.path.to_ascii_lowercase()) {
                continue;
            }
            if let Ok(slice) = arc.raw_slice(mi)
                && bsg::is_bsg_magic(slice)
            {
                jobs.push((ti, key.clone(), arc.clone(), mi));
            }
        }
    }
    task.stage(tr!("导出 BSG 图片为 PNG", "Exporting BSG images to PNG"), jobs.len() as u64);

    let per_arc: Vec<std::sync::atomic::AtomicUsize> = (0..targets.len()).map(|_| std::sync::atomic::AtomicUsize::new(0)).collect();
    jobs.par_iter().for_each(|(ti, akey, arc, mi)| {
        let member = &arc.entries[*mi].path;
        let res = task.each(format!("{akey}/{member}"), || -> Result<bool> {
            task.check()?;
            let raw = arc.raw_slice(*mi)?;
            let dec = bsg::decode(raw)?;
            let frame = dec.to_frame()?;
            let png = bsg::encode_png(&frame)?;
            let dest = workplace::pic_png(work, &archive_folder_name(akey), member)?;
            atomic_write(&dest, |tmp| Ok(std::fs::write(tmp, &png)?))?;
            Ok(true)
        });
        if res.ok().flatten().unwrap_or(false) {
            per_arc[*ti].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
    });
    task.end_quiet();

    let mut ok = 0usize;
    let mut done_arcs = 0usize;
    for (ti, (key, _)) in targets.iter().enumerate() {
        let n = per_arc[ti].load(std::sync::atomic::Ordering::Relaxed);
        if n > 0 {
            done_arcs += 1;
            ok += n;
            let dir = PIC_PNG.under(work).join(archive_folder_name(key));
            task.put(Line::ok(Cat::Export, key.clone()).to(&dir, &bases).value(qty(n, "张图", "images")));
        }
    }
    if ok == 0 {
        task.total(Line::info(Cat::Export, nothing_written(0)));
    } else {
        task.total(Line::ok(Cat::Export, format!("{} · {}", qty(done_arcs, "封包", "archives"), qty(ok, "张图", "images"))));
    }
    Ok(())
}

fn cmd_pic_convert(root: &Path, work: &Path, specs: &[String], only: &[String], task: &Task) -> Result<()> {
    let data = BishopData::open(root.to_path_buf(), Some(task))?;
    let arc_filter: HashSet<String> = specs.iter().map(|s| archive_folder_name(s).to_ascii_lowercase()).collect();

    let mut by_folder: HashMap<String, (String, Arc<Archive>)> = HashMap::new();
    for (k, a) in &data.archives {
        by_folder.insert(archive_folder_name(k).to_ascii_lowercase(), (k.clone(), a.clone()));
    }

    let jobs = pic::finished(work, only, |folder| {
        let low = folder.to_ascii_lowercase();
        if !arc_filter.is_empty() && !arc_filter.contains(&low) {
            return Ok(Some(Vec::new()));
        }
        let Some((_, arc)) = by_folder.get(&low) else { return Ok(None) };
        let list: Vec<(String, Shape)> = arc
            .entries
            .iter()
            .enumerate()
            .filter_map(|(mi, e)| {
                let raw = arc.raw_slice(mi).ok()?;
                bsg::is_bsg_magic(raw).then(|| (e.path.clone(), Shape::Single))
            })
            .collect();
        Ok(Some(list))
    })?;

    let conv = pic::convert(
        work,
        &jobs,
        |job| {
            let (_, arc) = by_folder
                .get(&job.archive.to_ascii_lowercase())
                .ok_or_else(|| anyhow::anyhow!("{}", trf!("找不到封包：{}", "Archive not found: {}", job.archive)))?;
            let mi = arc.find(&job.member).ok_or_else(|| anyhow::anyhow!("{}", trf!("封包中找不到成员：{}", "Member not found: {}", job.member)))?;
            let orig = arc.raw_slice(mi)?;
            let png_bytes = vnab_core::fsx::read(&job.path)?;
            let frame = bsg::decode_standard_image(&png_bytes)?;
            let encoded = bsg::reencode_matching_original(orig, &frame)?;
            Ok((encoded, false))
        },
        task,
    )?;

    if conv.outputs.is_empty() {
        task.total(Line::info(Cat::Import, nothing_written(0)));
    } else {
        task.total(Line::ok(Cat::Import, trf!("转回 {}", "Converted {}", qty(conv.outputs.len(), "张图", "images"))).to(&PIC_NEW.under(work), &[work, root]));
    }
    Ok(())
}

fn cmd_pic_import(root: &Path, work: &Path, specs: &[String], task: &Task) -> Result<()> {
    let data = BishopData::open(root.to_path_buf(), Some(task))?;
    let all_new = pic::new_files(work)?;
    if all_new.is_empty() {
        task.put(Line::info(Cat::Import, pic::nothing_new()));
        return Ok(());
    }
    let arc_filter: HashSet<String> = specs.iter().map(|s| archive_folder_name(s).to_ascii_lowercase()).collect();

    let mut written_arcs = 0usize;
    let mut replaced_total = 0usize;
    for (folder, members) in &all_new {
        if !arc_filter.is_empty() && !arc_filter.contains(&folder.to_ascii_lowercase()) {
            continue;
        }
        let Some(ai) = data.find_archive(folder) else {
            bail!("{}", trf!("pic\\new 中的封包名 {folder} 不存在于游戏目录", "Archive {folder} in pic\\new not found in game directory"));
        };
        let (key, orig) = &data.archives[ai];
        let out_path = ARCHIVE_OUT.under(work).join(key);
        let base_path = base_archive(&orig.path, &out_path, |p| Ok(bsa::probe_file(p)?.is_some()))?;
        let base = if base_path == orig.path { orig.clone() } else { Arc::new(Archive::open(&base_path)?) };

        let mut replacements: HashMap<usize, Vec<u8>> = HashMap::new();
        for (member, p) in members {
            let mi = base.find(member).ok_or_else(|| anyhow::anyhow!("{}", trf!("{key} 中找不到成员 {member}", "Member {member} not found in {key}")))?;
            replacements.insert(mi, vnab_core::fsx::read(p)?);
        }
        if replacements.is_empty() {
            continue;
        }
        bsa::repack(&base, &replacements, &[], &HashSet::new(), &out_path)?;
        record_base_stamp(&orig.path, &out_path)?;
        replaced_total += replacements.len();
        written_arcs += 1;
        task.put(Line::ok(Cat::Pack, key.clone()).to(&out_path, &[work, root]).value(trf!(
            "替换 {} / {}",
            "Replaced {} / {}",
            count(replacements.len()),
            count(base.entries.len())
        )));
    }

    if written_arcs == 0 {
        task.total(Line::info(Cat::Import, nothing_written(0)));
    } else {
        task.total(Line::ok(
            Cat::Import,
            trf!("{} · 替换 {}", "{} · {} replaced", qty(written_arcs, "封包", "archives"), qty(replaced_total, "张图", "images")),
        ));
    }
    Ok(())
}

fn cmd_pic_gallery(root: &Path, work: &Path, do_export: bool, task: &Task) -> Result<()> {
    let data = Arc::new(BishopData::open(root.to_path_buf(), Some(task))?);
    let Some(gal) = BishopGallery::build(data)? else {
        task.put(Line::info(Cat::List, tr!("未找到 cg.dat 或立绘资源", "No cg.dat or sprite assets found")));
        return Ok(());
    };
    let groups = gal.index();
    if do_export {
        let mut pairs = Vec::new();
        for g in &groups {
            for item in &g.items {
                for (vk, _) in gal.variants(&item.key) {
                    pairs.push((item.key.clone(), vk));
                }
            }
        }
        let n = gal.export_with(&pairs, work, &GalleryExport::default(), task)?;
        task.total(Line::ok(Cat::Export, qty(n, "张图", "images")));
        return Ok(());
    }
    let mut table = Table::new(&[tr!("分组", "Group"), tr!("条目>", "Items>"), tr!("差分>", "Variants>"), tr!("分类", "Category")]);
    let mut total_items = 0usize;
    let mut total_vars = 0usize;
    for g in &groups {
        let vars: usize = g.items.iter().map(|i| i.count.unwrap_or(0)).sum();
        total_items += g.items.len();
        total_vars += vars;
        table.row([g.name.clone(), count(g.items.len()), count(vars), g.shelf.title().to_owned()]);
    }
    let head = Line::info(Cat::List, tr!("图库", "Gallery")).value(format!("{} · {}", qty(total_items, "项", "items"), qty(total_vars, "张图", "images")));
    task.put(Group::new(head).all().open().with(table));
    task.total(Line::ok(
        Cat::List,
        format!("{} · {} · {}", qty(groups.len(), "组", "groups"), qty(total_items, "条目", "items"), qty(total_vars, "差分", "variants")),
    ));
    let _ = Shelf::ALL;
    Ok(())
}

fn cmd_audio_export(root: &Path, work: &Path, specs: &[String], only: &[String], task: &Task) -> Result<()> {
    let data = BishopData::open(root.to_path_buf(), Some(task))?;
    let targets = resolve_archives(&data, specs)?;
    let filter: HashSet<String> = only.iter().map(|s| s.replace('\\', "/").to_ascii_lowercase()).collect();
    let bases = [work, root];

    let mut jobs: Vec<(usize, String, Arc<Archive>, usize)> = Vec::new();
    for (ti, (key, arc)) in targets.iter().enumerate() {
        for (mi, e) in arc.entries.iter().enumerate() {
            if !filter.is_empty() && !filter.contains(&e.path.to_ascii_lowercase()) {
                continue;
            }
            if let Ok(slice) = arc.raw_slice(mi)
                && slice.starts_with(b"OggS")
                && !vnab_core::media::is_ogg_video(slice)
            {
                jobs.push((ti, key.clone(), arc.clone(), mi));
            }
        }
    }
    task.stage(tr!("导出 OGG 音频", "Exporting OGG audio"), jobs.len() as u64);
    let per_arc: Vec<std::sync::atomic::AtomicUsize> = (0..targets.len()).map(|_| std::sync::atomic::AtomicUsize::new(0)).collect();
    jobs.par_iter().for_each(|(ti, akey, arc, mi)| {
        let member = &arc.entries[*mi].path;
        let res = task.each(format!("{akey}/{member}"), || -> Result<bool> {
            task.check()?;
            let raw = arc.raw_slice(*mi)?;
            let dest = workplace::join_member(&AUDIO_RAW.under(work).join(archive_folder_name(akey)), member)?;
            atomic_write(&dest, |tmp| Ok(std::fs::write(tmp, raw)?))?;
            Ok(true)
        });
        if res.ok().flatten().unwrap_or(false) {
            per_arc[*ti].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
    });
    task.end_quiet();

    let mut ok = 0usize;
    let mut done_arcs = 0usize;
    for (ti, (key, _)) in targets.iter().enumerate() {
        let n = per_arc[ti].load(std::sync::atomic::Ordering::Relaxed);
        if n > 0 {
            done_arcs += 1;
            ok += n;
            let dir = AUDIO_RAW.under(work).join(archive_folder_name(key));
            task.put(Line::ok(Cat::Export, key.clone()).to(&dir, &bases).value(qty(n, "音频", "audio clips")));
        }
    }
    if ok == 0 {
        task.total(Line::info(Cat::Export, nothing_written(0)));
    } else {
        task.total(Line::ok(Cat::Export, format!("{} · {}", qty(done_arcs, "封包", "archives"), qty(ok, "音频", "audio clips"))));
    }
    Ok(())
}

fn cmd_save_export(root: &Path, work: &Path, only: &[String], thumb: bool, task: &Task) -> Result<()> {
    let data = BishopData::open(root.to_path_buf(), Some(task))?;
    let filter: HashSet<String> = only.iter().map(|s| s.to_ascii_lowercase()).collect();
    let expected_md5 = (!data.meta.bsxx_code_md5.is_empty()).then_some(data.meta.bsxx_code_md5.as_str());

    let label_names: Vec<String> = match data.bsxx_path.as_ref() {
        Some(p) => {
            let bytes = vnab_core::fsx::read(p)?;
            BsxScript::parse(&bytes).with_context(|| p.display().to_string())?.labels.into_iter().map(|l| l.name).collect()
        }
        None => Vec::new(),
    };
    let thumb_dims = data.save_thumb_dims();

    let out_dir = Text::Save.txt().under(work);
    let mut written = 0usize;
    for sp in &data.save_files {
        task.check()?;
        let fname = sp.file_name().map_or_else(String::new, |n| n.to_string_lossy().into_owned());
        let low = fname.to_ascii_lowercase();
        if !filter.is_empty() && !filter.contains(&low) {
            continue;
        }
        let raw = vnab_core::fsx::read(sp)?;
        if low == "common.dat" {
            let cs = CommonSave::parse(&raw)?;
            let toml_text = cs.to_toml_string(expected_md5)?;
            atomic_write(&out_dir.join(format!("{fname}.toml")), |tmp| Ok(std::fs::write(tmp, toml_text.as_bytes())?))?;
            written += 1;
        } else if is_save_slot_name(&low) {
            let slot = SaveSlot::parse(&raw, thumb_dims)?;
            let scene_title =
                usize::try_from(slot.label_id).ok().and_then(|i| label_names.get(i)).and_then(|lbl| data.meta.scene_names.get(lbl)).map(String::as_str);
            let toml_text = slot.to_toml_string(expected_md5, scene_title)?;
            atomic_write(&out_dir.join(format!("{fname}.toml")), |tmp| Ok(std::fs::write(tmp, toml_text.as_bytes())?))?;
            if thumb && let Some(ref frame) = slot.thumbnail {
                let png = bsg::encode_png(frame)?;
                atomic_write(&out_dir.join(format!("{fname}.png")), |tmp| Ok(std::fs::write(tmp, &png)?))?;
            }
            written += 1;
        }
    }

    if written == 0 {
        task.total(Line::info(Cat::Export, nothing_written(0)));
    } else {
        task.total(Line::ok(Cat::Export, qty(written, "存档", "saves")).to(&out_dir, &[work, root]));
    }
    Ok(())
}

fn cmd_save_import(root: &Path, work: &Path, only: &[String], task: &Task) -> Result<()> {
    let data = BishopData::open(root.to_path_buf(), Some(task))?;
    let wk_dir = workplace::wk_dir(work, Text::Save, Path::new(""), task)?;
    let filter: HashSet<String> = only.iter().map(|s| s.to_ascii_lowercase()).collect();

    let thumb_dims = data.save_thumb_dims();
    // 先全部解析与构建，确保原子性（任一 TOML 出错则不写出任何文件）
    let mut staged: Vec<(PathBuf, Vec<u8>)> = Vec::new();
    for sp in &data.save_files {
        task.check()?;
        let fname = sp.file_name().map_or_else(String::new, |n| n.to_string_lossy().into_owned());
        let low = fname.to_ascii_lowercase();
        if !is_save_slot_name(&low) {
            continue;
        }
        if !filter.is_empty() && !filter.contains(&low) {
            continue;
        }
        let toml_path = wk_dir.join(format!("{fname}.toml"));
        if !toml_path.is_file() {
            continue;
        }
        let toml_text = vnab_core::fsx::read_text(&toml_path)?;
        let slot: SaveSlot = toml::from_str(&toml_text).with_context(|| toml_path.display().to_string())?;
        let png_path = wk_dir.join(format!("{fname}.png"));
        let new_thumb = if png_path.is_file() { Some(bsg::decode_standard_image(&vnab_core::fsx::read(&png_path)?)?) } else { None };
        let orig = vnab_core::fsx::read(sp)?;
        let patched = slot.patch_binary(&orig, new_thumb.as_ref(), thumb_dims)?;
        staged.push((SAVE_OUT.under(work).join(&fname), patched));
    }

    ensure!(!staged.is_empty(), "{}", tr!("save\\wk 中没有可回写的存档 TOML", "No save TOMLs found in save\\wk to import"));
    for (dest, bytes) in &staged {
        atomic_write(dest, |tmp| Ok(std::fs::write(tmp, bytes)?))?;
    }
    task.total(Line::ok(Cat::Import, qty(staged.len(), "存档", "saves")).to(&SAVE_OUT.under(work), &[work, root]));
    Ok(())
}

fn cmd_data_export(root: &Path, work: &Path, task: &Task) -> Result<()> {
    let data = BishopData::open(root.to_path_buf(), Some(task))?;
    let out_dir = Text::Data.txt().under(work);
    let mut written = 0usize;

    if let Some(ref ini) = data.ini {
        let text = ini.to_toml_string()?;
        atomic_write(&out_dir.join("bsxx.ini.toml"), |tmp| Ok(std::fs::write(tmp, text.as_bytes())?))?;
        written += 1;
    }
    if let Some(ref cfg) = data.cfg {
        let text = cfg.to_toml_string()?;
        atomic_write(&out_dir.join("bsxx.cfg.toml"), |tmp| Ok(std::fs::write(tmp, text.as_bytes())?))?;
        written += 1;
    }
    if let Some(ref cg) = data.cg {
        let text = cg.to_toml_string()?;
        atomic_write(&out_dir.join("cg.dat.toml"), |tmp| Ok(std::fs::write(tmp, text.as_bytes())?))?;
        written += 1;
    }
    if !data.scenes.is_empty() {
        let text = data::scene_dat_to_toml(&data.scenes)?;
        atomic_write(&out_dir.join("scene.dat.toml"), |tmp| Ok(std::fs::write(tmp, text.as_bytes())?))?;
        written += 1;
    }

    if written == 0 {
        task.total(Line::info(Cat::Export, nothing_written(0)));
    } else {
        task.total(Line::ok(Cat::Export, qty(written, "数据表", "data tables")).to(&out_dir, &[work, root]));
    }
    Ok(())
}

/// 去掉 `.bsa` / `.mod` 扩展名作为工作目录子文件夹名。
#[must_use]
pub fn archive_folder_name(key: &str) -> String {
    let base = key.replace('\\', "/");
    let leaf = base.rsplit('/').next().unwrap_or(&base);
    if let Some(stem) =
        leaf.strip_suffix(".bsa").or_else(|| leaf.strip_suffix(".BSA")).or_else(|| leaf.strip_suffix(".mod")).or_else(|| leaf.strip_suffix(".MOD"))
    {
        stem.to_owned()
    } else {
        leaf.to_owned()
    }
}

/// 交互式菜单条目。
#[must_use]
pub fn menu() -> Vec<MenuEntry> {
    let pick_arcs =
        || Ask::Pick {
            prompt: tr!("选择封包（留空表示全部）", "Pick archives (empty = all)").into(), source: "archives".into(), multi: true, flag: None
        };
    vec![
        MenuEntry {
            group: tr!("信息", "Info").into(),
            title: tr!("游戏概览", "Game overview").into(),
            note: tr!("标题、分辨率、脚本 MD5 与封包统计", "Title, resolution, script MD5 and archive summary").into(),
            args: vec!["info".into()],
            asks: Vec::new(),
        },
        MenuEntry {
            group: tr!("封包", "Archives").into(),
            title: tr!("列出封包成员", "List archive members").into(),
            note: tr!("BSArc v1/v2/v3 成员清单", "BSArc v1/v2/v3 member list").into(),
            args: vec!["pak".into(), "list".into()],
            asks: Vec::new(),
        }
        .ask(pick_arcs()),
        MenuEntry {
            group: tr!("封包", "Archives").into(),
            title: tr!("解包 BSArc", "Extract BSArc").into(),
            note: format!("→ {}", ARCHIVE_UNPACK.note()),
            args: vec!["pak".into(), "extract".into()],
            asks: Vec::new(),
        }
        .ask(pick_arcs()),
        MenuEntry {
            group: tr!("封包", "Archives").into(),
            title: tr!("回封 BSArc", "Repack BSArc").into(),
            note: format!("→ {}", ARCHIVE_OUT.note()),
            args: vec!["pak".into(), "pack".into()],
            asks: Vec::new(),
        }
        .ask(pick_arcs()),
        MenuEntry {
            group: tr!("脚本与文本", "Script & Text").into(),
            title: tr!("反汇编 bsxx.dat", "Disassemble bsxx.dat").into(),
            note: format!("→ {}", Text::Scr.txt().note()),
            args: vec!["scr".into(), "export".into()],
            asks: Vec::new(),
        },
        MenuEntry {
            group: tr!("脚本与文本", "Script & Text").into(),
            title: tr!("校验并写出 bsxx.dat", "Validate and write bsxx.dat").into(),
            note: format!("→ {}", ARCHIVE_OUT.note()),
            args: vec!["scr".into(), "import".into()],
            asks: Vec::new(),
        },
        MenuEntry {
            group: tr!("脚本与文本", "Script & Text").into(),
            title: tr!("导出双行译文（◇◆）", "Export two-line text (◇◆)").into(),
            note: format!("→ {}", Text::Msg.txt().note()),
            args: vec!["msg".into(), "export".into()],
            asks: Vec::new(),
        },
        MenuEntry {
            group: tr!("脚本与文本", "Script & Text").into(),
            title: tr!("回注双行译文到 bsxx.dat", "Import two-line text into bsxx.dat").into(),
            note: format!("→ {}", ARCHIVE_OUT.note()),
            args: vec!["msg".into(), "import".into()],
            asks: Vec::new(),
        },
        MenuEntry {
            group: tr!("图片", "Images").into(),
            title: tr!("导出 BSG 为 PNG", "Export BSG to PNG").into(),
            note: format!("→ {}", PIC_PNG.note()),
            args: vec!["pic".into(), "export".into()],
            asks: Vec::new(),
        }
        .ask(pick_arcs()),
        MenuEntry {
            group: tr!("图片", "Images").into(),
            title: tr!("修图 PNG 转回 BSG", "Convert edited PNG back to BSG").into(),
            note: format!("→ {}", PIC_NEW.note()),
            args: vec!["pic".into(), "convert".into()],
            asks: Vec::new(),
        },
        MenuEntry {
            group: tr!("图片", "Images").into(),
            title: tr!("用 pic\\new 回封图片", "Repack images from pic\\new").into(),
            note: format!("→ {}", ARCHIVE_OUT.note()),
            args: vec!["pic".into(), "import".into()],
            asks: Vec::new(),
        },
        MenuEntry {
            group: tr!("图片", "Images").into(),
            title: tr!("列出图库分类", "List gallery groups").into(),
            note: tr!("cg.dat 鉴赏与立绘汇总", "cg.dat CG gallery and sprite summary").into(),
            args: vec!["pic".into(), "gallery".into()],
            asks: Vec::new(),
        },
        MenuEntry {
            group: tr!("图片", "Images").into(),
            title: tr!("打开图库查看器", "Open gallery viewer").into(),
            note: tr!("预览官方 CG 与立绘差分", "Preview official CG and sprite variations").into(),
            args: vec!["pic".into(), "viewer".into()],
            asks: Vec::new(),
        },
        MenuEntry {
            group: tr!("音频 / 存档 / 数据", "Audio / Saves / Data").into(),
            title: tr!("导出 OGG 音频", "Export OGG audio").into(),
            note: format!("→ {}", AUDIO_RAW.note()),
            args: vec!["audio".into(), "export".into()],
            asks: Vec::new(),
        }
        .ask(pick_arcs()),
        MenuEntry {
            group: tr!("音频 / 存档 / 数据", "Audio / Saves / Data").into(),
            title: tr!("导出存档元数据", "Export save metadata").into(),
            note: format!("→ {}", Text::Save.txt().note()),
            args: vec!["save".into(), "export".into()],
            asks: Vec::new(),
        },
        MenuEntry {
            group: tr!("音频 / 存档 / 数据", "Audio / Saves / Data").into(),
            title: tr!("回写存档元数据", "Import save metadata").into(),
            note: format!("→ {}", SAVE_OUT.note()),
            args: vec!["save".into(), "import".into()],
            asks: Vec::new(),
        },
        MenuEntry {
            group: tr!("音频 / 存档 / 数据", "Audio / Saves / Data").into(),
            title: tr!("导出配置与鉴赏数据表", "Export config and gallery tables").into(),
            note: format!("→ {}", Text::Data.txt().note()),
            args: vec!["data".into(), "export".into()],
            asks: Vec::new(),
        },
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bsx::build_synthetic_script;
    use crate::data::CgDat;

    #[test]
    fn command_line() {
        let _guard = crate::UI_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        vnab_kit::cli::check(&TOOL, menu).unwrap();
    }

    #[test]
    fn cli_end_to_end_pak_msg_pic_data() {
        let tmp = std::env::temp_dir().join(format!("vnab_bishop_cli_e2e_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();
        let work = tmp.join("workplace");

        let frame = vnab_core::browse::Frame { width: 4, height: 4, channels: 4, pixels: vec![90; 64], delay_ms: 0 };
        let bsg_raw = bsg::encode_bsg_mode1(&frame, None).unwrap();
        bsa::pack(&tmp.join("Graphics.bsa"), Version::V3, &[("bg/bg01.bsg", bsg_raw.as_slice())]).unwrap();
        let orig_bsxx = build_synthetic_script(&["L00_001"], &["芳乃"], &["「おはよう」"]);
        let orig_md5 = BsxScript::parse(&orig_bsxx).unwrap().code_md5();
        std::fs::write(tmp.join("bsxx.dat"), &orig_bsxx).unwrap();
        std::fs::write(tmp.join("cg.dat"), CgDat::synthetic_v2(&["bg01"])).unwrap();
        std::fs::write(tmp.join("bsxx.cfg"), b"[main window]\nwidth = 1024\nheight = 768\n").unwrap();

        let run_cli = |extra: &[&str]| -> Result<()> {
            let mut args = vec!["-g".to_owned(), tmp.display().to_string(), "-w".to_owned(), work.display().to_string()];
            args.extend(extra.iter().map(|s| (*s).to_owned()));
            run(&args, &Task::silent())
        };

        run_cli(&["info"]).unwrap();
        run_cli(&["scr", "export"]).unwrap();
        assert!(Text::Scr.txt().under(&work).join("bsxx.txt").is_file());

        // msg export -> edit -> msg import 保持字节码 MD5 不变
        run_cli(&["msg", "export"]).unwrap();
        let msg_txt = Text::Msg.txt().under(&work).join("bsxx").join("bsxx.txt");
        let content = std::fs::read_to_string(&msg_txt).unwrap();
        let edited = content.replace("◆000002◆dlg◆「おはよう」", "◆000002◆dlg◆「早上好」");
        let wk_dir = Text::Msg.wk().under(&work).join("bsxx");
        std::fs::create_dir_all(&wk_dir).unwrap();
        std::fs::write(wk_dir.join("bsxx.txt"), edited).unwrap();
        run_cli(&["msg", "import"]).unwrap();
        let out_bsxx = std::fs::read(ARCHIVE_OUT.under(&work).join("bsxx.dat")).unwrap();
        let parsed = BsxScript::parse(&out_bsxx).unwrap();
        assert_eq!(parsed.code_md5(), orig_md5);
        assert_eq!(parsed.messages[0], "「早上好」");

        // pic export -> edit -> pic convert -> pic import
        run_cli(&["pic", "export"]).unwrap();
        let png_src = workplace::pic_png(&work, "Graphics", "bg/bg01.bsg").unwrap();
        assert!(png_src.is_file());
        let fix_dest = workplace::PIC_FIX_FINISH.under(&work).join("Graphics").join("bg").join("bg01.bsg.png");
        std::fs::create_dir_all(fix_dest.parent().unwrap()).unwrap();
        let frame2 = vnab_core::browse::Frame { width: 4, height: 4, channels: 4, pixels: vec![200; 64], delay_ms: 0 };
        std::fs::write(&fix_dest, bsg::encode_png(&frame2).unwrap()).unwrap();
        run_cli(&["pic", "convert"]).unwrap();
        run_cli(&["pic", "import"]).unwrap();
        let out_arc = Archive::open(&ARCHIVE_OUT.under(&work).join("Graphics.bsa")).unwrap();
        let dec = bsg::decode(out_arc.raw_slice(out_arc.find("bg/bg01.bsg").unwrap()).unwrap()).unwrap().to_frame().unwrap();
        assert_eq!(dec.pixels, frame2.pixels);

        // data export
        run_cli(&["data", "export"]).unwrap();
        assert!(Text::Data.txt().under(&work).join("cg.dat.toml").is_file());

        let _ = std::fs::remove_dir_all(&tmp);
    }
}
