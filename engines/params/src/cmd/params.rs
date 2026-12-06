//! `vnab params params …`：`params.dat` 概要、导出 TOML 与回封。

use std::path::PathBuf;

use anyhow::{Context, Result, bail};
use clap::{Args, Subcommand};

use super::game::GameCtx;
use crate::params::{self, Params, toml_io};
use crate::text;
use vnab_core::Task;
use vnab_core::log::{Cat, Group, Line, Pairs, count, size};
use vnab_core::workplace::{ARCHIVE_OUT, Text};
use vnab_kit::cli::{Back, undecodable};

/// 数据表文本里 params.dat 的文件名（`data\txt\params.toml`，密钥 `params.key.bin` 在旁边）。
pub const PARAMS_TOML: &str = "params.toml";

#[derive(Subcommand)]
pub enum ParamsCmd {
    /// 导出为 TOML（另存一份 .key.bin 密钥）
    Export {
        /// params.dat，默认用游戏目录里的
        input: Option<PathBuf>,
        /// 输出 TOML，默认 <工作目录>\data\txt\params.toml
        #[arg(short, long, value_name = "文件")]
        out: Option<PathBuf>,
        #[command(flatten)]
        enc: Encodings,
    },
    /// 把 TOML 回封成 params.dat
    Import {
        /// TOML，默认 <工作目录>\data\wk\params.toml（工作稿里没有时先从 data\txt 复制）
        input: Option<PathBuf>,
        /// 输出，默认 <工作目录>\archive\out\params.dat
        #[arg(short, long, value_name = "文件")]
        out: Option<PathBuf>,
        #[command(flatten)]
        enc: Encodings,
    },
    /// 显示概要：版本、尺寸、资源数等
    Info {
        /// params.dat，默认用游戏目录里的
        input: Option<PathBuf>,
        #[command(flatten)]
        enc: Encodings,
    },
}

/// 旧版（v02～v04）字符串的编码；v05+ 是 UTF-16，两项都不起作用。
#[derive(Args, Clone)]
pub struct Encodings {
    /// 显示文字（标题、副标题、品牌、版权、默认人名）的编码：任何编码名或代码页号（如 cp932、gbk、utf-8、936）；auto = 逐个试 cp932、gbk、utf-8，解得开的唯一才认。导出默认 auto；回封默认用 TOML 里记下的编码
    #[arg(long, value_name = "编码")]
    pub encoding: Option<String>,
    /// 文件名、资源名、场景标签等标识符的编码；要和封包、脚本里的名字匹配，一般不改。默认同上
    #[arg(long, value_name = "编码")]
    pub name_encoding: Option<String>,
}

impl Encodings {
    /// 导出：命令行 > 试出来的（[`params::probe_text`]；v05 起是 UTF-16，用不到）。标识符默认同显示文字。
    fn for_export(&self, bytes: &[u8]) -> Result<params::LegacyCp> {
        let text = match self.encoding.as_deref().map(text::codepage).transpose()?.flatten() {
            Some(cp) => cp,
            None => params::probe_text(bytes)?.unwrap_or(text::ENGINE),
        };
        let names = self.name_encoding.as_deref().map(text::codepage).transpose()?.flatten().unwrap_or(text);
        Ok(params::LegacyCp { text, names })
    }

    /// 回封：命令行 > TOML 记录（v02～v04 导出时都记）；都没有就报错。v05 起是 UTF-16、用不到。
    fn for_import(&self, recorded: toml_io::Recorded, legacy: bool) -> Result<params::LegacyCp> {
        let given = |o: &Option<String>| o.as_deref().map(text::codepage).transpose().map(Option::flatten);
        let (t, n) = (given(&self.encoding)?.or(recorded.text), given(&self.name_encoding)?.or(recorded.names));
        if !legacy {
            return Ok(params::LegacyCp { text: t.unwrap_or(text::ENGINE), names: n.unwrap_or(text::ENGINE) });
        }
        let Some(text) = t else {
            bail!(
                "{}",
                tr!(
                    "TOML 里没有记编码（导出时会记下），用 --encoding / --name-encoding 指定",
                    "the TOML records no encoding (exports record it); give --encoding / --name-encoding"
                )
            )
        };
        Ok(params::LegacyCp { text, names: n.unwrap_or(text) })
    }
}

/// 实际使用的编码。
fn show_encodings(p: &Params, cp: params::LegacyCp, task: &Task) {
    if p.version().is_ok_and(|v| v.legacy()) {
        task.info(Cat::Encoding, trf!("文本：{} · 标识符：{}", "text: {} · identifiers: {}", cp.text.name(), cp.names.name()));
    } else {
        task.info(Cat::Encoding, tr!("UTF-16LE（v05+ 固定）", "UTF-16LE (fixed from v05+)"));
    }
}

fn input(game: &GameCtx, input: Option<PathBuf>) -> Result<PathBuf> {
    let p = match input {
        Some(p) => p,
        None => game.path("params.dat")?,
    };
    Ok(if p.is_dir() { p.join("params.dat") } else { p })
}

pub fn run(game: &mut GameCtx, cmd: ParamsCmd, task: &Task) -> Result<()> {
    match cmd {
        ParamsCmd::Export { input: i, out, enc } => {
            let path = input(game, i)?;
            let bytes = crate::fsx::read(&path)?;
            let cp = enc.for_export(&bytes)?;
            let (p, bad) = params::read_with_bad(&bytes, cp).with_context(|| trf!("解析 {} 失败", "Failed to parse {}", path.display()))?;
            show_encodings(&p, cp, task);
            let out = out.unwrap_or_else(|| game.text_txt(Text::Data).join(PARAMS_TOML));
            toml_io::export(&p, &out, cp)?;
            summary(&p, task);
            task.put(Line::info(Cat::Key, tr!("封包密钥", "Archive key")).to(&toml_io::key_path(&out), &game.bases()).value(size(p.system.key.len() as u64)));
            if bad > 0 {
                // 回封（params import）用同一编码时还原原字节；换编码时会因解不出的字节报错。
                undecodable(task, bad, cp.text.name(), Back::SameEncoding, "--encoding", &["params.dat"]);
            }
            task.total(Line::ok(Cat::Export, game.shown(&path)).to(&out, &game.bases()));
        }
        ParamsCmd::Import { input: i, out, enc } => {
            // 工作稿：TOML 和它指向的密钥文件，wk 里没有的先从 txt 复制。
            let path = match i {
                Some(p) => game.resolve_wk(Text::Data, p, task)?,
                None => game.wk_file(Text::Data, PARAMS_TOML, task)?,
            };
            let text = crate::fsx::read_text(&path)?;
            let parsed = toml_io::parse_doc(&text).with_context(|| trf!("解析 {} 失败", "Failed to parse {}", path.display()))?;
            let dir = path.parent().unwrap_or(std::path::Path::new("."));
            let key_in_dir = dir.join(&parsed.key_file);
            if !key_in_dir.is_file() {
                // 工作稿在 data\wk 下且尚未复制密钥文件时，按工作稿规矩从 data\txt 复制；
                // 两边都没有时直接报错，绝不静默回退到游戏原 params.dat 的密钥。
                game.resolve_wk(Text::Data, key_in_dir.clone(), task)?;
            }
            let recorded = parsed.recorded;
            let mut p = parsed.into_params(dir).with_context(|| trf!("解析 {} 失败", "Failed to parse {}", path.display()))?;
            let cp = enc.for_import(recorded, p.version()?.legacy())?;
            show_encodings(&p, cp, task);
            params::recode_legacy(&mut p, recorded, cp)?;
            let bytes = params::write(&p, cp)?;
            let out = out.unwrap_or_else(|| game.dir(ARCHIVE_OUT).join("params.dat"));
            crate::fsx::write(&out, &bytes)?;
            task.total(Line::ok(Cat::Pack, game.shown(&path)).to(&out, &game.bases()));
        }
        ParamsCmd::Info { input: i, enc } => {
            let path = input(game, i)?;
            let bytes = crate::fsx::read(&path)?;
            let cp = enc.for_export(&bytes)?;
            let p = params::read(&bytes, cp).with_context(|| trf!("解析 {} 失败", "Failed to parse {}", path.display()))?;
            summary(&p, task);
        }
    }
    Ok(())
}

/// params.dat 的概要：一个键值块。
fn summary(p: &Params, task: &Task) {
    let g = &p.system;
    let ver = p.header.strip_prefix("[SCR-PARAMS]").unwrap_or(&p.header);
    let full_title = format!("{} {}", g.title, g.append_title).trim().to_owned();
    let game_line = if g.brand.is_empty() {
        format!("{full_title}（{}×{}）", g.width, g.height)
    } else {
        format!("{full_title}（{} · {}×{}）", g.brand, g.width, g.height)
    };
    let mut kv = Pairs::new("");
    kv.add(tr!("头标识", "Header"), p.header.clone());
    kv.add(tr!("游戏", "Game"), game_line);
    kv.add(tr!("默认人名", "Default name"), format!("{}{}", g.family_name, g.given_name));
    kv.add(
        tr!("合成定义", "Composition"),
        trf!(
            "Pattern {} · 图层组 {} · 分组 {} / {}",
            "Pattern {} · layer sets {} · groups {} / {}",
            count(p.pattern.items.len()),
            count(p.pattern.layer_sets.len()),
            count(p.pattern.groups.len()),
            count(p.pattern.groups2.len())
        ),
    );
    kv.add(tr!("场景演示", "Scenes/Demos"), trf!("场景标签 {} · 演示 {}", "scene labels {} · demos {}", count(p.scene_labels.len()), count(g.demos.len())));
    kv.add(tr!("封包密钥", "Archive key"), if g.key.is_empty() { tr!("无", "None").to_owned() } else { size(g.key.len() as u64) });
    task.put(Group::new(Line::info(Cat::Read, "params.dat").value(ver)).all().open().with(kv));
}
