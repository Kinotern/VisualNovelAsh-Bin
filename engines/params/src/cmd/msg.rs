//! `vnab params msg …`：`message.dat` 文本导出、导入与拆分合并。

use crate::io::hex;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use clap::{Args, Subcommand};

use super::game::GameCtx;
use crate::link::Archive;
use crate::msg::config::Config;
use crate::msg::textfmt::{self, ScriptUse, Texts};
use crate::msg::{MessageFile, workflow};
use crate::scr::{Op, Script};
use crate::text::{self, Codepage};
use vnab_core::Task;
use vnab_core::log::{Cat, Group, Line, Pairs, count, noun, verb};
use vnab_core::workplace::{ANALYSIS_EXE, ARCHIVE_OUT, Text};
use vnab_kit::cli::{Back, undecodable};

/// 双行文本的文件名（`msg\txt\message.txt`、`msg\wk\message.txt`）。
pub const MESSAGE_TXT: &str = "message.txt";

#[derive(Args, Clone)]
pub struct MsgOptions {
    /// 文本配置 ini（检查、占位符、编码、加密），默认 <工作目录>\cfg\wk\message_config.ini（工作稿里没有时从 cfg\txt 复制，那里也没有就先在 cfg\txt 写出内置默认）
    #[arg(long, value_name = "文件")]
    ini: Option<PathBuf>,
    /// 不做分支交换和检查，只做纯文本往返
    #[arg(long)]
    no_workflow: bool,
}

#[derive(Subcommand)]
pub enum MsgCmd {
    /// 导出 ◇◆ 文本
    Export {
        /// message.dat，默认游戏目录的
        input: Option<PathBuf>,
        /// 输出，默认 <工作目录>\msg\txt\message.txt
        #[arg(short, long, value_name = "文件")]
        out: Option<PathBuf>,
        /// message.dat 的编码（任何编码名或代码页号，如 cp932、gbk、utf-8、936；auto = 试出来的）；不写时用 ini 配置段的，再没有就试：cp932、gbk、utf-8 里解得开的，几种都解得开时用 params.dat 里的名字核对
        #[arg(long, value_name = "编码")]
        encoding: Option<String>,
        /// 不按脚本标注（不读 scr.arc）
        #[arg(long)]
        plain: bool,
        #[command(flatten)]
        opts: MsgOptions,
    },
    /// 导入译文，生成新的 message.dat（附带检查报告）
    Import {
        /// 译文，默认 <工作目录>\msg\wk\message.txt（工作稿里没有时先从 msg\txt 复制）
        input: Option<PathBuf>,
        /// 原版 message.dat，默认游戏目录的
        #[arg(long, value_name = "文件")]
        base: Option<PathBuf>,
        /// 输出，默认 <工作目录>\archive\out\message.dat
        #[arg(short, long, value_name = "文件")]
        out: Option<PathBuf>,
        /// 原版的编码（auto = 试出来的）；不写时用 ini 配置段的，再没有就试：cp932、gbk、utf-8 里解得开的，几种都解得开时用 params.dat 里的名字核对
        #[arg(long, value_name = "编码")]
        read_encoding: Option<String>,
        /// 写入的编码；不写时用 ini 配置段的，再没有就和读取编码一样
        #[arg(long, value_name = "编码")]
        encoding: Option<String>,
        /// 不加密（不写时按 ini，ini 没写就照原文件）
        #[arg(long)]
        no_encrypt: bool,
        /// 加密密钥（十六进制，如 FF）
        #[arg(long, value_name = "密钥")]
        key: Option<String>,
        #[command(flatten)]
        opts: MsgOptions,
    },
    /// 按脚本拆分：每个脚本一个文件，共用的放 _shared.txt（需要游戏目录的 scr.arc）
    Split {
        /// 输出目录，默认 <工作目录>\msg\txt
        #[arg(short, long, value_name = "目录")]
        out: Option<PathBuf>,
        /// message.dat 的编码（任何编码名或代码页号，如 cp932、gbk、utf-8、936；auto = 试出来的）；不写时用 ini 配置段的，再没有就试：cp932、gbk、utf-8 里解得开的，几种都解得开时用 params.dat 里的名字核对
        #[arg(long, value_name = "编码")]
        encoding: Option<String>,
        #[command(flatten)]
        opts: MsgOptions,
    },
    /// 把拆分目录里的译文合并回整份文本
    Merge {
        /// 拆分目录，默认 <工作目录>\msg\wk（工作稿里没有的先从 msg\txt 复制）
        dir: Option<PathBuf>,
        /// 底本，默认 <拆分目录>\_base_message.txt
        #[arg(long, value_name = "文件")]
        base: Option<PathBuf>,
        /// 输出，默认 <工作目录>\msg\wk\message.txt
        #[arg(short, long, value_name = "文件")]
        out: Option<PathBuf>,
    },
}

/// 用的配置文件：路径、是不是这次才写出的默认配置。
struct IniFile {
    path: PathBuf,
    fresh: bool,
}

fn config(game: &GameCtx, opts: &MsgOptions, task: &Task) -> Result<(Config, IniFile)> {
    use crate::msg::config::{DEFAULT_INI, FILE};
    if let Some(path) = opts.ini.clone() {
        if !path.try_exists().with_context(|| trf!("无法读取 {}", "cannot read {}", path.display()))? {
            bail!(trf!("找不到配置文件 {}", "Config file not found: {}", path.display()))
        }
        return Ok((Config::load(&path)?, IniFile { path, fresh: false }));
    }
    // 工作目录里还没有配置：内置默认写到 cfg\txt，再照 txt / wk 规则复制到 cfg\wk，之后改 wk 里的。
    let txt = game.text_txt(Text::Cfg).join(FILE);
    let wk = Text::Cfg.wk().under(&game.work).join(FILE);
    let exists = |p: &Path| p.try_exists().with_context(|| trf!("无法读取 {}", "cannot read {}", p.display()));
    let fresh = !exists(&wk)? && !exists(&txt)?;
    if fresh {
        crate::fsx::write(&txt, DEFAULT_INI.as_bytes())?;
    }
    let path = game.wk_file(Text::Cfg, FILE, task)?;
    Ok((Config::load(&path)?, IniFile { path, fresh }))
}

fn onoff(b: bool) -> &'static str {
    if b { tr!("开", "on") } else { tr!("关", "off") }
}

/// 编码及其来源（命令行 / 配置 / 引擎 / 同读取编码）。
#[derive(Clone, Copy)]
struct Picked {
    cp: Codepage,
    from: &'static str,
}

/// 回注时写入的东西：编码及来源、是否加密、密钥、密钥来源。
struct WriteSide {
    cp: Picked,
    encrypt: bool,
    key: u8,
    key_from: &'static str,
}

/// 这次操作实际用到的配置（已和命令行参数合并后的结果）：一个键值块。
fn show_config(game: &GameCtx, ini: &IniFile, cfg: &Config, opts: &MsgOptions, read: Picked, write: Option<&WriteSide>, task: &Task) {
    let mut kv = Pairs::new("");
    let shown = game.shown(&ini.path);
    let file = if ini.fresh { trf!("{shown}（新建默认模板）", "{shown} (new default template)") } else { shown };
    kv.add(tr!("配置文件", "Config file"), file).full = ini.path.display().to_string();
    let prof_label = if cfg.profile_name.is_empty() { format!("[{}]", cfg.profile) } else { format!("[{}] {}", cfg.profile, cfg.profile_name) };
    kv.add(tr!("配置段", "Profile"), prof_label);
    kv.add(tr!("读取编码", "Input encoding"), trf!("{}（{}）", "{} ({})", read.cp.name(), read.from));
    if let Some(w) = write {
        kv.add(tr!("写入编码", "Output encoding"), trf!("{}（{}）", "{} ({})", w.cp.cp.name(), w.cp.from));
        if w.encrypt && w.key != 0 {
            kv.add(tr!("加密", "Encryption"), trf!("开 · 密钥 {:02X}（{}）", "on · key {:02X} ({})", w.key, w.key_from));
        } else {
            kv.add(tr!("加密", "Encryption"), tr!("关", "off"));
        }
    }
    let ph: Vec<String> = cfg.placeholders.items.iter().map(|(n, b)| format!("{n}={}", hex(b))).collect();
    kv.add(tr!("占位符", "Placeholders"), if ph.is_empty() { tr!("无", "None").to_owned() } else { ph.join(" · ") });
    if opts.no_workflow {
        kv.add(tr!("流程", "Workflow"), tr!("--no-workflow（跳过分支交换与检查）", "--no-workflow (skip branch swap & checks)"));
    } else {
        let swap = if cfg.adjust_branches {
            let each = if cfg.adjust_details { tr!(" · 逐条输出", " · detailed") } else { "" };
            trf!("开 · #1 ↔ #{}{each}", "on · #1 ↔ #{}{each}", cfg.adjust_msg_id + 1)
        } else {
            tr!("关", "off").to_owned()
        };
        kv.add(tr!("分支交换", "Branch swap"), swap);
        if let Some(w) = write {
            let dash = || "—".to_owned();
            kv.add(tr!("行宽", "Line width"), cfg.line_width.map_or_else(dash, |n| n.to_string()));
            kv.add(tr!("行数", "Lines"), cfg.max_lines.map_or_else(dash, |n| n.to_string()));
            kv.add(tr!("长度检查", "Length check"), onoff(cfg.length_check));
            kv.add(tr!("占位符检查", "Placeholder check"), onoff(cfg.placeholder_check));
            kv.add(tr!("GBK 检查", "GBK check"), if w.cp.cp == Codepage::Gbk { onoff(cfg.gbk_check) } else { tr!("不适用", "n/a") });
        }
    }
    let cfg_name = ini.path.file_name().map_or_else(|| "message_config.ini".to_owned(), |n| n.to_string_lossy().into_owned());
    task.put(Group::new(Line::info(Cat::Config, cfg_name).value(read.cp.name())).all().open().with(kv));
}

fn load(game: &GameCtx, input: Option<PathBuf>) -> Result<(PathBuf, MessageFile)> {
    let path = match input {
        Some(p) => p,
        None => game.path("message.dat")?,
    };
    let msg = MessageFile::parse(&crate::fsx::read(&path)?).with_context(|| trf!("解析 {} 失败", "Failed to parse {}", path.display()))?;
    Ok((path, msg))
}

/// 编码优先级：命令行 > ini 配置段 > `default`（及其说明）。命令行写 `auto` 也是 `default`。
fn codepage(arg: Option<&String>, cfg: Option<Codepage>, default: impl FnOnce() -> Result<Picked>) -> Result<Picked> {
    let arg = arg.map(|a| text::codepage(a)).transpose()?;
    match (arg, cfg) {
        (Some(Some(cp)), _) => Ok(Picked { cp, from: tr!("命令行", "command line") }),
        (None, Some(c)) => Ok(Picked { cp: c, from: tr!("配置段", "profile") }),
        _ => default(),
    }
}

/// 读取编码：命令行 > ini 配置段 > 试出来的（[`MessageFile::probe`]，有游戏目录时用 params.dat 核对）。
fn read_codepage(game: &mut GameCtx, msg: &MessageFile, cfg: &Config, arg: Option<&String>) -> Result<Picked> {
    codepage(arg, cfg.read_encoding, || {
        let params = if game.root.is_some() { Some(game.params()?) } else { None };
        Ok(Picked { cp: msg.probe(params, &cfg.placeholders)?, from: tr!("自动探测", "auto-probed") })
    })
}

/// 导出完报一声解不出的字节：文本里写成 `{\xHH}`；回注时原版里有解不出的字节就报错（见 `msg import`），要换读取编码重新导出。
fn report_undecodable(msg: &MessageFile, cp: Codepage, task: &Task) {
    let bad = msg.undecodable(cp);
    if bad > 0 {
        undecodable(task, bad, cp.name(), Back::Refused, "--encoding", &["message.dat"]);
    }
}

pub fn run(game: &mut GameCtx, cmd: MsgCmd, task: &Task) -> Result<()> {
    match cmd {
        MsgCmd::Export { input, out, encoding, plain, opts } => {
            let (cfg, ini) = config(game, &opts, task)?;
            let (path, msg) = load(game, input)?;
            let rp = read_codepage(game, &msg, &cfg, encoding.as_ref())?;
            let cp = rp.cp;
            show_config(game, &ini, &cfg, &opts, rp, None, task);
            msg.check_commands()?;
            let mut texts = Texts::decode(&msg, cp, &cfg.placeholders);
            texts.verify(&msg, cp, &cfg.placeholders)?;
            let mut report = workflow::Report::default();
            if !opts.no_workflow {
                workflow::adjust_branches(&mut texts, &msg, &cfg, &mut report)?;
            }
            let out = out.unwrap_or_else(|| game.text_txt(Text::Msg).join(MESSAGE_TXT));
            // 有 scr.arc 时按脚本标注（每段属于哪个脚本、共用的条目被谁用）；没有游戏目录、没有 scr.arc 时照常导出，
            // 有而读不了就报错（不要标注用 --plain）。
            let annotate = !plain && game.root.as_ref().map(|r| r.join("scr.arc").try_exists()).transpose()?.unwrap_or(false);
            let text = if annotate {
                let uses = script_uses(game, &msg)
                    .with_context(|| tr!("按脚本标注要读 scr.arc；不要标注就加 --plain", "annotating by script needs scr.arc; add --plain to skip it"))?;
                textfmt::export_annotated(&msg, &texts, &uses)
            } else {
                textfmt::export(&msg, &texts)
            };
            textfmt::write(&out, &text)?;
            task.info(Cat::Read, stats(&msg));
            if report.swapped > 0 {
                task.info(
                    Cat::Check,
                    tr!(format!("分支交换 {} 处", count(report.swapped)), format!("{} {}", count(report.swapped), noun(report.swapped, "branch swaps"))),
                );
            }
            report_undecodable(&msg, cp, task);
            let review = vnab_kit::pairs::Review::default();
            review.check("message.dat", &text);
            review.report(task);
            task.total(Line::ok(Cat::Export, game.shown(&path)).to(&out, &game.bases()));
        }
        MsgCmd::Import { input, base, out, read_encoding, encoding, no_encrypt, key, opts } => {
            let (cfg, ini) = config(game, &opts, task)?;
            let (_, mut msg) = load(game, base)?;
            let rp = read_codepage(game, &msg, &cfg, read_encoding.as_ref())?;
            let rcp = rp.cp;
            let bad = msg.undecodable(rcp);
            if bad > 0 {
                bail!(tr!(
                    format!("原版 message.dat 有 {} 处字节不是 {}，回注不了 — 用 --read-encoding 指定原版的编码", count(bad), rcp.name()),
                    format!(
                        "the original message.dat has {} {} that {} not {} and cannot be imported into — give its encoding with --read-encoding",
                        count(bad),
                        noun(bad, "bytes"),
                        verb(bad, "is", "are"),
                        rcp.name()
                    )
                ));
            }
            let wp = codepage(encoding.as_ref(), cfg.write_encoding, || Ok(Picked { cp: rcp, from: tr!("同读取编码", "same as the input") }))?;
            let wcp = wp.cp;
            let encrypt = if no_encrypt { false } else { cfg.encrypt.unwrap_or(msg.encrypted != 0) };
            let (key, key_from) = match key {
                Some(k) => (
                    u8::from_str_radix(k.trim_start_matches("0x"), 16).with_context(|| trf!("密钥“{k}”不是十六进制字节", "Key \"{k}\" is not a hex byte"))?,
                    tr!("命令行", "command line"),
                ),
                None => match cfg.key {
                    Some(k) => (k, tr!("配置", "config")),
                    None => (msg.key, tr!("原文件", "original file")),
                },
            };
            show_config(game, &ini, &cfg, &opts, rp, Some(&WriteSide { cp: wp, encrypt, key, key_from }), task);
            let input = match input {
                Some(p) => game.resolve_wk(Text::Msg, p, task)?,
                None => game.wk_file(Text::Msg, MESSAGE_TXT, task)?,
            };
            let source = textfmt::read(&input)?;
            msg.check_commands()?;
            let mut texts = Texts::decode(&msg, rcp, &cfg.placeholders);
            texts.verify(&msg, rcp, &cfg.placeholders)?;
            let mut report = workflow::Report::default();
            if !opts.no_workflow {
                workflow::adjust_branches(&mut texts, &msg, &cfg, &mut report)?;
            }
            let original = texts.clone();
            let applied = textfmt::apply(&mut texts, &msg, &source).with_context(|| input.display().to_string())?;
            let kept = textfmt::keep_variable_names(&mut texts, &original, &cfg.placeholders);
            if !kept.is_empty() {
                task.warn_list(
                    Cat::Import,
                    tr!(
                        format!("{} 处变量说话人没写回 — 引擎按变量显示名字，照原文", count(kept.len())),
                        format!(
                            "{} {} {} not written back — the engine shows them from variables, the original is kept",
                            count(kept.len()),
                            noun(kept.len(), "variable speakers"),
                            verb(kept.len(), "was", "were")
                        )
                    ),
                    &kept,
                );
            }
            task.put(
                Line::info(
                    Cat::Read,
                    tr!(
                        format!(
                            "{} 有名字 {} 个，选项 {} 个，正文 {} 条",
                            game.shown(&input),
                            count(applied.names),
                            count(applied.choices),
                            count(applied.bodies)
                        ),
                        format!(
                            "{} has {} {}, {} {}, {} {}",
                            game.shown(&input),
                            count(applied.names),
                            noun(applied.names, "names"),
                            count(applied.choices),
                            noun(applied.choices, "choices"),
                            count(applied.bodies),
                            noun(applied.bodies, "bodies")
                        )
                    ),
                )
                .full_path(&input),
            );
            if !opts.no_workflow {
                workflow::after_import(&texts, &original, &cfg, wcp, &mut report)?;
            }
            let out = out.unwrap_or_else(|| game.dir(ARCHIVE_OUT).join("message.dat"));
            // 有编码错误时先把完整检查结果（含行宽、占位符）打出来再停，不然只看得到编码这一项。
            if report.encoding_errors > 0 {
                show_report(&report, &game.work, &out, &game.bases(), task)?;
                bail!(tr!(
                    format!("{} 处字符无法使用 {} 表示，没有生成 {} — 改好译文后重新回注", count(report.encoding_errors), wcp.name(), game.shown(&out)),
                    format!(
                        "{} {} can't be encoded in {}; {} was not written — fix the translation and import again",
                        count(report.encoding_errors),
                        noun(report.encoding_errors, "characters"),
                        wcp.name(),
                        game.shown(&out)
                    )
                ));
            }
            // 导出时换过分支槽位的，写回二进制前按逆序换回，保证未修改往返逐字节一致。
            if !opts.no_workflow {
                workflow::restore_branches(&mut texts, &msg, &cfg)?;
            }
            // 换编码时，没翻译的条目里的重码（按原编码写成转义的字符）照字符重新编码；读写同一编码时不动。
            for s in texts.names.iter_mut().chain(&mut texts.choices).chain(&mut texts.bodies) {
                *s = text::recode_keeping_names(s, rcp, wcp)?;
            }
            texts.encode_into(&mut msg, wcp, &cfg.placeholders).with_context(|| {
                trf!(
                    "写入编码 {}，来源：{} — 别的编码用 --encoding 指定",
                    "output encoding {}, from {} — give another one with --encoding",
                    wcp.name(),
                    wp.from
                )
            })?;
            msg.encrypted = u8::from(encrypt && key != 0);
            msg.key = key;
            let bytes = msg.build()?;
            crate::fsx::write(&out, &bytes)?;
            show_report(&report, &game.work, &out, &game.bases(), task)?;
            task.total(Line::ok(Cat::Import, game.shown(&input)).to(&out, &game.bases()));
        }
        MsgCmd::Split { out, encoding, opts } => {
            let (cfg, ini) = config(game, &opts, task)?;
            let (_, msg) = load(game, None)?;
            let rp = read_codepage(game, &msg, &cfg, encoding.as_ref())?;
            let cp = rp.cp;
            show_config(game, &ini, &cfg, &opts, rp, None, task);
            msg.check_commands()?;
            let uses = script_uses(game, &msg)?;
            let mut texts = Texts::decode(&msg, cp, &cfg.placeholders);
            texts.verify(&msg, cp, &cfg.placeholders)?;
            let mut report = workflow::Report::default();
            if !opts.no_workflow {
                workflow::adjust_branches(&mut texts, &msg, &cfg, &mut report)?;
            }
            let out = out.unwrap_or_else(|| game.text_txt(Text::Msg));
            let (files, stats) = textfmt::split(&msg, &texts, &uses);
            let review = vnab_kit::pairs::Review::default();
            for (name, text) in &files {
                textfmt::write(&out.join(name), text)?;
                review.check(name, text);
            }
            // 以前拆出来、现在没有可翻译文字的脚本文件：不删（可能写了东西），提醒一下。
            let stale: Vec<String> = stats.empty.iter().map(|f| out.join(f)).filter(|p| p.is_file()).map(|p| game.shown(&p)).collect();
            textfmt::write(&out.join("_base_message.txt"), &textfmt::export_annotated(&msg, &texts, &uses))?;
            crate::fsx::write(&out.join("_map.toml"), map_toml(&uses)?.as_bytes())?;
            task.info(
                Cat::Export,
                trf!(
                    "共用正文 {} → _shared.txt · 未引用正文 {} → _orphan.txt",
                    "{} shared → _shared.txt · {} unreferenced → _orphan.txt",
                    count(stats.shared),
                    count(stats.orphan)
                ),
            );
            if !stats.empty.is_empty() {
                task.info(
                    Cat::Skip,
                    trf!("{} 无可见文本（仅控制指令）", "{} have no visible text (control only)", crate::cmd::qty(stats.empty.len(), "脚本", "scripts")),
                );
            }
            if !stale.is_empty() {
                task.warn_list(
                    Cat::Note,
                    tr!(
                        format!("{} 个以前拆出来的文件，脚本现在没有可翻译的文字 — 没删，可以自己删掉", count(stale.len())),
                        format!(
                            "{} {} {} to scripts that now have nothing to translate — not deleted, remove them yourself",
                            count(stale.len()),
                            noun(stale.len(), "previously split files"),
                            verb(stale.len(), "belongs", "belong")
                        )
                    ),
                    &stale,
                );
            }
            review.report(task);
            report_undecodable(&msg, cp, task);
            task.total(Line::ok(Cat::Export, crate::cmd::qty(stats.scripts, "脚本", "scripts")).to(&out, &game.bases()));
        }
        MsgCmd::Merge { dir, base, out } => {
            let dir = match dir {
                Some(d) => d,
                None => game.wk_dir(Text::Msg, "", task)?,
            };
            let base = base.unwrap_or_else(|| dir.join("_base_message.txt"));
            let base_text = textfmt::read(&base)?;
            let out = out.unwrap_or_else(|| Text::Msg.wk().under(&game.work).join(MESSAGE_TXT));
            let fix = out.with_file_name(format!("{}_fix.txt", out.file_stem().unwrap_or_default().to_string_lossy()));
            let mut parts = Vec::new();
            for p in textfmt::split_parts(&dir, &[&out, &fix, &base])? {
                let name = p.file_name().unwrap_or_default().to_string_lossy().into_owned();
                parts.push((name, textfmt::read(&p)?));
            }
            let (merged, s) = textfmt::merge(&base_text, &parts)?;
            textfmt::write(&out, &merged)?;
            task.info(Cat::Read, trf!("汇总 {} 条（已修改 {} 条）", "Collected {} ({} modified)", count(s.collected), count(s.changed)));
            task.total(Line::ok(Cat::Save, crate::cmd::qty(parts.len(), "文件", "files")).to(&out, &game.bases()));
        }
    }
    Ok(())
}

/// message.dat 里有什么。
fn stats(msg: &MessageFile) -> String {
    let ver = String::from_utf8_lossy(&msg.version);
    tr!(
        format!(
            "message.dat v{ver} · 正文 {} · 人名 {} · 选项 {} · 指令 {}",
            count(msg.bodies.len()),
            count(msg.names.len()),
            count(msg.choices.len()),
            count(msg.commands.len())
        ),
        format!(
            "message.dat v{ver} · {} · {} · {} · {}",
            crate::cmd::qty(msg.bodies.len(), "正文", "bodies"),
            crate::cmd::qty(msg.names.len(), "人名", "names"),
            crate::cmd::qty(msg.choices.len(), "选项", "choices"),
            crate::cmd::qty(msg.commands.len(), "指令", "commands"),
        )
    )
}

/// 检查报告：没有问题写一行；有问题写一组（计数 + 明细），完整清单写进 `analysis\<名>.report.txt`（不污染 `archive\out`）。
fn show_report(report: &workflow::Report, work: &Path, out: &Path, bases: &[&Path], task: &Task) -> Result<()> {
    let counts = [
        (tr!("分支交换", "branch swaps"), report.swapped),
        (tr!("占位符", "placeholders"), report.placeholder_warnings),
        (tr!("行宽和结构", "width and structure"), report.length_warnings),
        (tr!("编码", "encoding"), report.encoding_errors),
    ];
    let parts: Vec<String> = counts.iter().filter(|(_, n)| *n > 0).map(|(k, n)| trf!("{k} {} 处", "{k} {}", count(*n))).collect();
    if report.lines.is_empty() {
        task.ok(Cat::Check, if parts.is_empty() { tr!("没有问题", "no problems").to_owned() } else { parts.join(tr!("，", ", ")) });
        return Ok(());
    }
    let stem = out.file_stem().map_or_else(|| "message".to_owned(), |s| s.to_string_lossy().into_owned());
    let path = ANALYSIS_EXE.under(work).with_file_name(format!("{stem}.report.txt"));
    crate::fsx::write(&path, report.lines.join("\n").as_bytes())?;
    let text = parts.join(tr!("，", ", "));
    let head = if report.encoding_errors > 0 { Line::error(Cat::Check, text) } else { Line::warn(Cat::Check, text) };
    task.put(Group::new(head).report(vnab_core::log::path(&path, bases), &path).list(&report.lines));
    Ok(())
}

/// 每个脚本引用的正文（text / menu 指令的 msg）和选项（menu 的 choices），按出现顺序。
/// 封包不完整、脚本解析不了、编号越界都报错（带脚本和指令位置）。
pub fn script_uses(game: &mut GameCtx, msg: &MessageFile) -> Result<Vec<ScriptUse>> {
    let sounds = game.sounds()?;
    let key = game.key()?.map(<[u8]>::to_vec);
    let path = game.path("scr.arc")?;
    let bytes = crate::fsx::read(&path)?;
    let arc = Archive::parse(&bytes).with_context(|| trf!("解析 {} 失败", "Failed to parse {}", path.display()))?;
    let mut entries: Vec<_> = arc.entries.iter().collect();
    entries.sort_by(|a, b| a.name.cmp(&b.name));
    let mut out = Vec::with_capacity(entries.len());
    for e in entries {
        let data = e.decode(arc.payload(&bytes, e), arc.version, key.as_deref())?;
        let s = Script::parse(&data, sounds).with_context(|| trf!("解析 {} 失败", "Failed to parse {}", e.name))?;
        let mut items = Vec::new();
        for ins in &s.code {
            (|| -> Result<()> {
                match &ins.op {
                    Op::Text(t) => items.extend(msg.bodies_of(t.message)?.into_iter().map(Ok)),
                    Op::Menu { choices, text, .. } => {
                        items.extend(msg.bodies_of(text.message)?.into_iter().map(Ok));
                        let mut group: Vec<usize> = choices.iter().map(|&c| msg.choice_of(c)).collect::<Result<_>>()?;
                        group.dedup();
                        if !group.is_empty() {
                            items.push(Err(group));
                        }
                    }
                    _ => {}
                }
                Ok(())
            })()
            .with_context(|| format!("{}@0x{:X} {}", e.name, ins.offset, ins.op.name()))?;
        }
        out.push(ScriptUse { file: e.name.clone(), items });
    }
    Ok(out)
}

fn map_toml(uses: &[ScriptUse]) -> Result<String> {
    #[derive(serde::Serialize)]
    struct Map<'a> {
        scripts: Vec<Entry<'a>>,
    }
    #[derive(serde::Serialize)]
    struct Entry<'a> {
        file: &'a str,
        messages: Vec<usize>,
        choices: Vec<usize>,
    }
    let scripts = uses
        .iter()
        .map(|u| {
            let mut messages: Vec<usize> = u.items.iter().filter_map(|i| i.as_ref().ok().copied()).collect();
            messages.sort_unstable();
            messages.dedup();
            let mut choices: Vec<usize> = u.items.iter().filter_map(|i| i.as_ref().err()).flatten().copied().collect();
            choices.sort_unstable();
            choices.dedup();
            Entry { file: &u.file, messages, choices }
        })
        .collect();
    crate::tomlfmt::to_string(
        &Map { scripts },
        tr!("每个脚本引用的正文编号（C 段）和选项编号（B 段）", "Message numbers (section C) and choice numbers (section B) used by each script"),
    )
}

#[cfg(test)]
mod tests {
    use vnab_core::Task;
    use vnab_core::workplace::Text;

    use super::{GameCtx, MsgOptions, config};
    use crate::msg::config::FILE;

    /// 文本配置：都没有时内置默认写到 cfg\txt，再复制到 cfg\wk 读；之后改 wk 里的就用 wk 里的，txt 不再覆盖它。
    #[test]
    fn config_lives_in_cfg_wk() {
        let dir = std::env::temp_dir().join(format!("vnab-params-cfg-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let game = GameCtx::new(None, Some(dir.clone())).unwrap();
        let opts = MsgOptions { ini: None, no_workflow: false };
        let task = Task::silent();
        let (_, ini) = config(&game, &opts, &task).unwrap();
        let wk = Text::Cfg.wk().under(&dir).join(FILE);
        assert!(ini.fresh && ini.path == wk && game.text_txt(Text::Cfg).join(FILE).is_file());
        std::fs::write(&wk, "ConfigurationID=\nMsgLengthSet=29\n■[0][x]\n").unwrap();
        let (cfg, ini) = config(&game, &opts, &task).unwrap();
        assert!(!ini.fresh);
        assert_eq!(cfg.line_width, Some(29));
        assert_eq!(crate::msg::config::Config::of_work(&dir).unwrap().line_width, Some(29));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// AdjustBranchMessages=True 往返：未改译文回注后与原 message.dat 逐字节一致，且检查报告落在 analysis\ 而非 archive\out\。
    #[test]
    fn adjust_branches_round_trip_and_report_dir() {
        use super::{MsgCmd, run};
        use crate::msg::{Body, Command, MessageFile};
        use vnab_core::workplace::{ANALYSIS_EXE, ARCHIVE_OUT};

        let dir = std::env::temp_dir().join(format!("vnab-params-msg-branch-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let root = dir.join("game");
        let work = dir.join("work");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("params.dat"), b"").unwrap();
        let msg = MessageFile {
            version: b"4.0".to_vec(),
            encrypted: 0,
            key: 0,
            legacy: None,
            names: vec![b"Hero".to_vec()],
            choices: vec![],
            bodies: vec![Body { text: b"first".to_vec(), voices: vec![], extra: vec![] }, Body { text: b"second".to_vec(), voices: vec![], extra: vec![] }],
            commands: vec![Command { name: 0, bodies: vec![0, 1] }],
            trailing: vec![],
        };
        let orig_bytes = msg.build().unwrap();
        std::fs::write(root.join("message.dat"), &orig_bytes).unwrap();
        let ini = dir.join("cfg.ini");
        std::fs::write(&ini, "ConfigurationID=\nAdjustBranchMessages=True\nAdjustMsgDetails=True\nAdjustMsgID=1\n■[0][x]\n").unwrap();

        let mut game = GameCtx::new(Some(root.clone()), Some(work.clone())).unwrap();
        let opts = MsgOptions { ini: Some(ini), no_workflow: false };
        let task = Task::silent();
        run(&mut game, MsgCmd::Export { input: None, out: None, encoding: Some("cp932".into()), plain: true, opts: opts.clone() }, &task).unwrap();
        run(
            &mut game,
            MsgCmd::Import {
                input: None,
                base: None,
                out: None,
                read_encoding: Some("cp932".into()),
                encoding: Some("cp932".into()),
                no_encrypt: false,
                key: None,
                opts,
            },
            &task,
        )
        .unwrap();
        let out_dat = ARCHIVE_OUT.under(&work).join("message.dat");
        assert_eq!(std::fs::read(&out_dat).unwrap(), orig_bytes, "未修改往返必须逐字节一致");
        assert!(!ARCHIVE_OUT.under(&work).join("message.report.txt").exists(), "报告不能写进 archive\\out");
        assert!(ANALYSIS_EXE.under(&work).with_file_name("message.report.txt").is_file(), "报告应写进 analysis\\");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
