//! `vnab params save …`：存档与系统数据（游戏目录 Save / Save_chs）。
//!
//! 按引擎自己写的文件名认：secret.ini（CG / 回想解锁）、env.ini（设置）、global.ini（全局参数）、unread.ini（已读）、
//! finfo.ini（封包目录缓存）、`save%04d_%02d.dat` / `qsave%02d.dat` / `asave%02d.dat`（存档）。

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use clap::Subcommand;

use super::game::GameCtx;
use crate::msg::MessageFile;
use crate::params::Params;
use crate::save::data::{Names, SaveData};
use crate::save::env::{Env, Profile};
use crate::save::finfo::Finfo;
use crate::save::global::Global;
use crate::save::secret::{Layout, Secret};
use crate::save::unread::{Unread, check_counts};
use crate::text::{self, Codepage, Placeholders};
use crate::vars::Variables;
use vnab_core::Task;
use vnab_core::log::{Cat, Group, Line, Table, count, items, noun, path};
use vnab_core::workplace::{SAVE_OUT, Text};
use vnab_kit::cli::{Back, undecodable as undecodable_warning};

#[derive(Subcommand)]
pub enum SaveCmd {
    /// 概要：每个存档文件的内容一行（解锁数、已读数、存档的台词与位置…）
    Info {
        /// 文件或目录，可多个；默认游戏目录的 Save 和 Save_chs
        paths: Vec<PathBuf>,
        /// 存档里字符串的编码（任何编码名或代码页号）；不写或 auto = 每个文件试 cp932、gbk、utf-8，几种都解得开时看字符串是不是原样出现在 message.dat 里
        #[arg(long, value_name = "编码")]
        encoding: Option<String>,
    },
    /// 导出成可读 TOML，默认到 <工作目录>\save\txt\<存档目录名>\
    Export {
        /// 文件或目录，可多个；默认游戏目录的 Save 和 Save_chs
        paths: Vec<PathBuf>,
        /// 输出目录；来源不止一个文件夹时在其下按存档目录名分子目录
        #[arg(short, long, value_name = "目录")]
        out: Option<PathBuf>,
        /// 存档里字符串的编码（任何编码名或代码页号）；不写或 auto = 每个文件试 cp932、gbk、utf-8，几种都解得开时看字符串是不是原样出现在 message.dat 里
        #[arg(long, value_name = "编码")]
        encoding: Option<String>,
    },
    /// 把改好的 TOML 写回存档，默认到 <工作目录>\save\out\<存档目录名>\（不动游戏目录）
    Import {
        /// TOML 文件或目录，可多个；默认 <工作目录>\save\wk 下全部（工作稿里没有的先从 save\txt 复制）
        paths: Vec<PathBuf>,
        /// 输出目录；来源不止一个文件夹时在其下按存档目录名分子目录
        #[arg(short, long, value_name = "目录")]
        out: Option<PathBuf>,
        /// 强制按这个编码写字符串（任何编码名或代码页号，如 cp932、gbk、utf-8、936），默认按 TOML 里 [file] encoding（即导出时的编码）
        #[arg(long, value_name = "编码")]
        encoding: Option<String>,
    },
    /// secret.ini 全部解锁（CG 鉴赏、回想），默认写到 <工作目录>\save\out\<存档目录名>\
    Unlock {
        /// secret.ini（或所在目录），可多个；默认游戏目录 Save、Save_chs 里的
        paths: Vec<PathBuf>,
        /// 同时把 unread.ini 全部标成已读（跳过时不再停在“未读”）
        #[arg(long)]
        read: bool,
        /// 输出目录；来源不止一个文件夹时在其下按存档目录名分子目录
        #[arg(short, long, value_name = "目录")]
        out: Option<PathBuf>,
    },
}

/// 引擎的存档文件名：`save%04d_%02d`、`qsave%02d`、`asave%02d` 加 `.dat`（%0Nd 至少 N 位）。
fn is_save_name(name: &str) -> bool {
    let digits = |s: &str, min: usize| s.len() >= min && s.bytes().all(|b| b.is_ascii_digit());
    let Some(stem) = name.strip_suffix(".dat") else { return false };
    if let Some(n) = stem.strip_prefix("qsave").or_else(|| stem.strip_prefix("asave")) {
        return digits(n, 2);
    }
    stem.strip_prefix("save").and_then(|n| n.split_once('_')).is_some_and(|(a, b)| digits(a, 4) && digits(b, 2))
}

/// 引擎认的存档 / 系统数据文件（按名字，见 [`is_save_name`]）的种类名；不是的为 None。浏览器的信息行、菜单用。
pub fn save_kind(file_name: &str) -> Option<&'static str> {
    Kind::of(Path::new(file_name)).map(Kind::label)
}

/// 是 secret.ini（CG / 回想的解锁记录）。
pub fn is_secret(file_name: &str) -> bool {
    Kind::of(Path::new(file_name)) == Some(Kind::Secret)
}

/// 能识别的存档文件种类。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Secret,
    Env,
    Global,
    Unread,
    Finfo,
    Save,
}

impl Kind {
    fn of(path: &Path) -> Option<Self> {
        let name = path.file_name()?.to_string_lossy().to_lowercase();
        Some(match name.as_str() {
            "secret.ini" => Self::Secret,
            "env.ini" => Self::Env,
            "global.ini" => Self::Global,
            "unread.ini" => Self::Unread,
            "finfo.ini" => Self::Finfo,
            n if is_save_name(n) => Self::Save,
            _ => return None,
        })
    }

    /// 导出的 TOML 是哪种。格式错误、没有 `[file] kind`、不认识的种类都报错。
    fn of_toml(text: &str) -> Result<Self> {
        let doc = crate::save::Doc::parse(text)?;
        Ok(match doc.string("file", "kind").context(tr!("不是 save export 导出的 TOML", "not a TOML from save export"))? {
            "secret" => Self::Secret,
            "env" => Self::Env,
            "global" => Self::Global,
            "unread" => Self::Unread,
            "finfo" => Self::Finfo,
            "save" => Self::Save,
            other => bail!(trf!("未知的 [file] kind = \"{other}\"", "[file] kind = \"{other}\" is unknown")),
        })
    }

    fn label(self) -> &'static str {
        match self {
            Self::Secret => tr!("解锁", "Unlocks"),
            Self::Env => tr!("设置", "Settings"),
            Self::Global => tr!("全局", "Global"),
            Self::Unread => tr!("已读", "Read"),
            Self::Finfo => tr!("封包缓存", "Arc cache"),
            Self::Save => tr!("存档", "Save"),
        }
    }
}

/// 解析好的文件。
enum Loaded {
    Secret(Secret),
    Env(Env),
    Global(Global),
    Unread(Unread),
    Finfo(Finfo),
    Save(SaveData),
}

/// 解析存档要用到的东西：params（密钥、CG 表、脚本名）、变量名、message.dat（台词注释、已读计数）、主程序（finfo.ini 的布局）。
struct Ctx {
    root: PathBuf,
    params: std::sync::Arc<Params>,
    vars: std::sync::Arc<Variables>,
    /// message.dat 和注释里用的编码。
    message: Option<(std::sync::Arc<MessageFile>, Codepage)>,
    config: std::sync::Arc<crate::msg::config::Config>,
    /// 主程序里的 finfo.ini 布局（从 GameCtx 缓存读取）。
    finfo_layout: Option<Option<crate::vars::FinfoLayout>>,
    /// global.ini 第 i 个数被本作哪些脚本读写（注释用）；由 [`Ctx::prepare`] 从 GameCtx 缓存填充。
    game_params: Option<std::collections::BTreeMap<usize, String>>,
}

impl Ctx {
    /// `cp`：注释里 message.dat 的编码（None = 试出来的，见 [`MessageFile::probe`]）。
    fn new(game: &mut GameCtx, cp: Option<Codepage>) -> Result<Self> {
        let params = game.params_arc()?;
        let config = game.config()?;
        let message = match game.message()? {
            Some(m) => {
                let cp = match cp {
                    Some(c) => c,
                    None => game.text_cp(None)?.context("message.dat")?,
                };
                Some((m, cp))
            }
            None => None,
        };
        Ok(Self { root: game.root()?.to_path_buf(), params, vars: game.vars_arc()?, message, config, finfo_layout: None, game_params: None })
    }

    fn ensure_finfo(&mut self, game: &mut GameCtx, kind: Kind) -> Result<()> {
        if kind == Kind::Finfo && self.finfo_layout.is_none() {
            self.finfo_layout = Some(game.finfo_layout()?);
        }
        Ok(())
    }

    /// env.ini 声音设置里名字的编码：主程序把 params.dat 里的名字转成窄字符串写的。试（[`text::probe`]），几种都解得开时
    /// 解出的名字都在 params.dat 里出现的那种才算匹配。
    fn sound_cp(&self, e: &Env) -> Result<Codepage> {
        let names = e.sound_strings();
        let check = |cp: Codepage| names.iter().filter(|n| !n.is_ascii()).all(|n| params_has_text(&self.params, &text::decode(n, cp)));
        text::probe(&names, &Placeholders::default(), check).context(tr!("env.ini 声音设置里名字的编码", "encoding of the names in the env.ini sound settings"))
    }

    /// 一个文件里字符串的编码：给了就用；没给就试（[`text::probe`]）。几种都解得开时用 message.dat 核对：文件里的字符串
    /// （存档的描述是当时那句台词、env.ini 里是角色名）原样出现在 message.dat 里，就是 message.dat 的编码。
    fn file_cp(&self, l: &Loaded, given: Option<Codepage>) -> Result<Codepage> {
        if let Some(cp) = given {
            return Ok(cp);
        }
        let samples: Vec<&[u8]> = match l {
            Loaded::Save(s) => vec![s.title.as_slice(), s.description.as_slice()],
            Loaded::Env(e) => e.strings(),
            _ => Vec::new(),
        };
        let linked = |cp: Codepage| {
            self.message.as_ref().is_some_and(|(m, mcp)| {
                *mcp == cp
                    && samples.iter().filter(|s| !s.is_ascii()).any(|s| {
                        let all = m.names.iter().chain(&m.choices).chain(m.bodies.iter().map(|b| &b.text));
                        all.into_iter().any(|t| t.windows(s.len()).any(|w| w == *s))
                    })
            })
        };
        text::probe(&samples, &self.config.placeholders, linked)
            .context(tr!("存档里字符串的编码（用 --encoding 指定）", "encoding of the strings in the save (give it with --encoding)"))
    }

    /// 导出 `kind` 前调用：global.ini 才需要扫脚本，算一次留着；finfo.ini 复用缓存的主程序布局。
    fn prepare(&mut self, game: &mut GameCtx, kind: Kind) -> Result<()> {
        self.ensure_finfo(game, kind)?;
        // 没有脚本封包就没有脚本的注释；有而读不了报错。
        if kind != Kind::Global || self.game_params.is_some() || !game.path("scr.arc")?.try_exists()? {
            return Ok(());
        }
        let uses = game.game_param_uses()?;
        let map = uses
            .iter()
            .map(|(&i, list)| {
                let tag = |r: bool, w: bool| match (r, w) {
                    (true, true) => tr!("读写", "read/write"),
                    (true, false) => tr!("读", "read"),
                    _ => tr!("写", "write"),
                };
                let shown: Vec<String> = list.iter().take(3).map(|(n, r, w)| trf!("{n}（{}）", "{n} ({})", tag(*r, *w))).collect();
                let n = list.len();
                let more = if n > 3 { tr!(format!(" 等 {n} 个脚本"), format!(" and {n} {} in total", noun(n, "scripts"))) } else { String::new() };
                let joined = shown.join(tr!("、", ", "));
                (i, trf!("脚本：{joined}{more}", "scripts: {joined}{more}"))
            })
            .collect();
        self.game_params = Some(map);
        Ok(())
    }

    fn key(&self) -> Result<Vec<u8>> {
        self.params.link_key().context(tr!("secret.ini、global.ini 要用 params.dat 的密钥", "secret.ini and global.ini need the key from params.dat"))
    }

    /// finfo.ini：布局由主程序的类型信息定（[`crate::vars::finfo_layout`]）；游戏目录里没有主程序时两种布局都试，
    /// 读得通、编得回原样的唯一一种才认。
    fn finfo(&self, bytes: &[u8]) -> Result<Finfo> {
        use crate::vars::FinfoLayout;
        let layout = match self.finfo_layout {
            Some(l) => l,
            None => crate::vars::finfo_layout(&self.root)?,
        };
        if let Some(layout) = layout {
            return Finfo::parse(bytes, layout);
        }
        let mut fits: Vec<Finfo> = [FinfoLayout::Flat, FinfoLayout::Tree].into_iter().filter_map(|l| Finfo::parse(bytes, l).ok()).collect();
        match fits.len() {
            1 => Ok(fits.remove(0)),
            n => bail!(
                "{}",
                trf!(
                    "游戏目录里没有主程序，finfo.ini 两种布局都试了，读得通的有 {n} 种，定不下来",
                    "no main program in the game directory; of the two finfo.ini layouts, {n} read the file, so it cannot be decided"
                )
            ),
        }
    }

    fn names(&self) -> Names<'_> {
        Names { params: Some(&self.params), vars: Some(&self.vars), message: self.message.as_ref().map(|(m, cp)| (m.as_ref(), *cp, &self.config.placeholders)) }
    }

    /// message.dat 的三组计数（unread.ini 用）。
    fn message_counts(&self) -> Option<[usize; 3]> {
        self.message.as_ref().map(|(m, _)| [m.commands.len(), m.choices.len(), m.bodies.len()])
    }

    fn load(&self, kind: Kind, bytes: &[u8]) -> Result<Loaded> {
        Ok(match kind {
            Kind::Secret => Loaded::Secret(Secret::parse(bytes)?),
            Kind::Env => Loaded::Env(Env::parse_for(bytes, &self.params.header)?),
            Kind::Global => Loaded::Global(Global::parse(bytes, &self.key()?)?),
            Kind::Unread => Loaded::Unread(Unread::parse(bytes)?),
            Kind::Finfo => Loaded::Finfo(self.finfo(bytes)?),
            Kind::Save => Loaded::Save(SaveData::parse(bytes)?),
        })
    }

    fn build(&self, l: &Loaded) -> Result<Vec<u8>> {
        Ok(match l {
            Loaded::Secret(s) => s.build(),
            Loaded::Env(e) => e.build(),
            Loaded::Global(g) => g.build(&self.key()?),
            Loaded::Unread(u) => u.build(),
            Loaded::Finfo(f) => f.build()?,
            Loaded::Save(s) => s.build(),
        })
    }

    fn to_toml(&self, l: &Loaded, name: &str, cp: Codepage) -> Result<String> {
        Ok(match l {
            Loaded::Secret(s) => Layout::new(&self.params)?.to_toml(s, name)?,
            Loaded::Env(e) => e.to_toml(name, cp, self.sound_cp(e)?),
            Loaded::Global(g) => g.to_toml(name, self.game_params.as_ref().unwrap_or(&Default::default())),
            Loaded::Unread(u) => u.to_toml(name),
            Loaded::Finfo(f) => f.to_toml(name, cp),
            Loaded::Save(s) => s.to_toml(name, cp, &self.names()),
        })
    }

    fn parse_toml(&self, kind: Kind, text: &str, forced: Option<Codepage>) -> Result<Loaded> {
        Ok(match kind {
            Kind::Secret => Loaded::Secret(Layout::new(&self.params)?.from_toml(text)?),
            Kind::Env => {
                let e = Env::from_toml_with(text, forced)?;
                // 没核实过的版本：布局是导出时试出来、记在 TOML 里的。
                if Profile::for_params_version(&self.params.header).is_ok_and(|want| e.profile != want) {
                    bail!(trf!(
                        "[file] layout / read_color 和这部作品（{}）的不一样",
                        "[file] layout / read_color differ from this title's ({})",
                        self.params.header
                    ));
                }
                Loaded::Env(e)
            }
            Kind::Global => Loaded::Global(Global::from_toml(text)?),
            Kind::Unread => Loaded::Unread(Unread::from_toml(text)?),
            Kind::Finfo => {
                let f = Finfo::from_toml_with(text, forced)?;
                let layout = match self.finfo_layout {
                    Some(l) => l,
                    None => crate::vars::finfo_layout(&self.root)?,
                };
                if layout.is_some_and(|l| f.layout != l) {
                    bail!(tr!("[file] layout 和这部作品的主程序不一样", "[file] layout differs from this title's main program"));
                }
                Loaded::Finfo(f)
            }
            Kind::Save => Loaded::Save(SaveData::from_toml_with(text, &self.names(), forced)?),
        })
    }

    /// 概要：存档是几列（表格对齐），其他文件一列。
    fn summary(&self, l: &Loaded, cp: Codepage) -> Result<Vec<String>> {
        Ok(match l {
            Loaded::Secret(s) => {
                let ((a, n), (b, m)) = Layout::new(&self.params)?.counts(s);
                vec![trf!("CG {} / {} · 回想 {} / {}", "CG {} / {} · recollection {} / {}", count(a), count(n), count(b), count(m))]
            }
            Loaded::Env(e) => {
                let (family, given) = e.names(cp);
                vec![trf!("主角 {family} {given}", "protagonist {family} {given}")]
            }
            Loaded::Global(g) => {
                vec![format!("w0={}, w1={}, w2={}, w3={} …", g.words[0], g.words[1], g.words[2], g.words[3])]
            }
            Loaded::Unread(u) => {
                let [(a, n), (b, m), (c, k)] = u.counts();
                let mut s = trf!("指令 {} / {} · 选项 {} / {}", "commands {} / {} · choices {} / {}", count(a), count(n), count(b), count(m));
                if u.has_body {
                    s.push_str(&trf!(" · 正文 {} / {}", " · bodies {} / {}", count(c), count(k)));
                }
                if let Some(note) = self.message_counts().and_then(|e| check_counts(u, e)) {
                    s.push_str(&trf!(" — {note}", " — {note}"));
                }
                vec![s]
            }
            Loaded::Finfo(f) => {
                vec![format!("{} · {}", crate::cmd::qty(f.archives.len(), "封包", "archives"), crate::cmd::qty(f.total as usize, "成员", "members"))]
            }
            Loaded::Save(s) => s.columns(cp, &self.names()).to_vec(),
        })
    }
}

/// 表格里的一行。
struct Row {
    kind: Kind,
    name: String,
    /// Ok = 概要各列；Err = 出错说明。
    cols: std::result::Result<Vec<String>, String>,
}

/// 文件夹里的排序：设置类文件在前，存档按 普通 → 快速 → 自动。
fn rank(kind: Kind, name: &str) -> (u8, String) {
    let k = match kind {
        Kind::Env => 0,
        Kind::Global => 1,
        Kind::Secret => 2,
        Kind::Unread => 3,
        Kind::Finfo => 4,
        Kind::Save if name.starts_with("save") => 5,
        Kind::Save if name.starts_with("qsave") => 6,
        Kind::Save => 7,
    };
    (k, name.to_owned())
}

/// 按所在文件夹分组（保持文件夹出现的顺序），组内按 [`rank`] 排。
fn by_folder(list: &[(PathBuf, Kind)]) -> Vec<(PathBuf, Vec<(PathBuf, Kind)>)> {
    let mut groups: Vec<(PathBuf, Vec<(PathBuf, Kind)>)> = Vec::new();
    for (f, k) in list {
        let dir = f.parent().map(Path::to_path_buf).unwrap_or_default();
        match groups.iter_mut().find(|(d, _)| *d == dir) {
            Some((_, v)) => v.push((f.clone(), *k)),
            None => groups.push((dir, vec![(f.clone(), *k)])),
        }
    }
    for (_, v) in &mut groups {
        v.sort_by_key(|(f, k)| rank(*k, &file_name(f).to_lowercase()));
    }
    groups
}

/// 截到 `width` 个显示宽度（按字素），超出加“…”。
fn clip(s: &str, width: usize) -> String {
    vnab_core::text::truncate(s, width)
}

/// 一个文件夹的一组：汇总行（文件夹、文件数），展开是两张表：设置类文件（种类、文件、摘要），存档（文件、存档点>、履历>、脚本、台词）。
/// `head` 是汇总行（列出 / 导出）；读不了的文件只写“见失败汇总”，原因由 `task.item_failed` 记。
fn print_folder(head: Line, rows: &[Row], task: &Task) {
    let failed = || tr!("—（见失败汇总）", "— (see failure summary)").to_owned();
    let mut other = Table::new(&[tr!("种类", "Kind"), tr!("文件", "File"), tr!("摘要", "Summary")]);
    let mut saves = Table::new(&[tr!("文件", "File"), tr!("存档点>", "Point>"), tr!("履历>", "History>"), tr!("脚本", "Script"), tr!("台词", "Line")]);
    for r in rows {
        match (&r.cols, r.kind) {
            (Ok(cols), Kind::Save) if cols.len() == 4 => saves.row([r.name.clone(), cols[1].clone(), cols[2].clone(), cols[0].clone(), clip(&cols[3], 40)]),
            (Ok(cols), Kind::Save) => saves.row([r.name.clone(), String::new(), String::new(), cols.join(" · "), String::new()]),
            (Err(_), Kind::Save) => saves.row([r.name.clone(), String::new(), String::new(), failed(), String::new()]),
            (Ok(cols), k) => other.row([k.label().to_owned(), r.name.clone(), cols.join(" · ")]),
            (Err(_), k) => other.row([k.label().to_owned(), r.name.clone(), failed()]),
        }
    }
    let mut g = Group::new(head).all().open();
    for t in [other, saves] {
        if !t.is_empty() {
            g.push(t);
        }
    }
    task.put(g);
}

/// 文件夹的汇总值：“N 文件 · M 存档”。
fn folder_value(rows: &[Row]) -> String {
    let saves = rows.iter().filter(|r| r.kind == Kind::Save).count();
    if saves > 0 {
        format!("{} · {}", crate::cmd::qty(rows.len(), "文件", "files"), crate::cmd::qty(saves, "存档", "saves"))
    } else {
        crate::cmd::qty(rows.len(), "文件", "files")
    }
}

/// `params` 的字符串字段里有没有包含 `needle`（直接遍历结构体，不整份序列化 TOML）。
fn params_has_text(p: &Params, needle: &str) -> bool {
    fn tag_has(t: &crate::params::SettingTag, needle: &str) -> bool {
        t.name.contains(needle) || t.pairs.iter().any(|[k, v]| k.contains(needle) || v.contains(needle)) || t.children.iter().any(|c| tag_has(c, needle))
    }
    let g = &p.system;
    if [
        g.title.as_str(),
        g.append_title.as_str(),
        g.brand.as_str(),
        g.copyright.as_str(),
        g.given_name.as_str(),
        g.family_name.as_str(),
        g.nested_name.as_str(),
    ]
    .iter()
    .any(|s| s.contains(needle))
    {
        return true;
    }
    if [&g.setting1, &g.setting2, &g.setting3].iter().any(|s| s.as_ref().is_some_and(|t| tag_has(t, needle))) {
        return true;
    }
    if g.voices.iter().chain(&g.sound_groups).any(|s| s.name.contains(needle) || s.primary.iter().chain(&s.secondary).any(|x| x.contains(needle))) {
        return true;
    }
    if g.byte_groups.iter().any(|b| b.name.contains(needle))
        || g.strings.iter().any(|s| s.contains(needle))
        || g.places.iter().any(|pl| pl.name.contains(needle))
        || g.scene_names.iter().any(|s| s.contains(needle))
        || g.nested.iter().flatten().any(|s| s.contains(needle))
        || g.thumbnails.iter().any(|t| t.strings.iter().any(|s| s.contains(needle)))
        || g.regist_cg.iter().any(|c| c.name.contains(needle) || c.items.iter().any(|i| i.name.contains(needle)))
        || g.regist_scene
            .iter()
            .any(|c| c.name.contains(needle) || c.items.iter().any(|i| i.name.contains(needle) || i.scenes.iter().any(|s| s.contains(needle))))
    {
        return true;
    }
    p.pattern.items.iter().any(|it| {
        it.name.contains(needle)
            || it.files.as_ref().is_some_and(|f| f.iter().any(|s| s.contains(needle)))
            || it.position.as_ref().is_some_and(|pos| pos.name.contains(needle))
            || it.convert.as_ref().is_some_and(|c| c.name.contains(needle))
    }) || p.pattern.groups.iter().chain(&p.pattern.groups2).any(|grp| grp.name.contains(needle))
        || p.scene_labels.iter().any(|l| l.name.contains(needle))
}

/// 命令行的编码；不写、`auto` 时为 None（每个文件试出来，见 [`Ctx::file_cp`]）。
fn codepage(encoding: Option<&String>) -> Result<Option<Codepage>> {
    Ok(encoding.map(|e| text::codepage(e)).transpose()?.flatten())
}

/// 按 `cp` 解不出的字节数（存档的标题和描述、env.ini 的主角名）。
fn undecodable(l: &Loaded, cp: Codepage) -> usize {
    match l {
        Loaded::Save(s) => text::undecodable(&s.title, cp) + text::undecodable(&s.description, cp),
        Loaded::Env(e) => {
            // 声音设置里的名字另外试编码（[`Ctx::sound_cp`]），不会有解不出的。
            e.strings().into_iter().map(|b| text::undecodable(b, cp)).sum()
        }
        _ => 0,
    }
}

/// 默认的存档目录：游戏目录下的 Save、Save_chs（存在的）。
fn default_dirs(game: &GameCtx) -> Result<Vec<PathBuf>> {
    let root = game.root()?;
    let dirs: Vec<PathBuf> = ["Save", "Save_chs"].iter().map(|d| root.join(d)).filter(|d| d.is_dir()).collect();
    if dirs.is_empty() {
        bail!(trf!(
            "{} 下没有 Save / Save_chs 目录；可以直接指定存档文件或目录",
            "No Save / Save_chs folder under {}; you can pass save files or folders directly",
            root.display()
        ));
    }
    Ok(dirs)
}

/// 展开成能识别的存档文件列表。
fn files(game: &GameCtx, paths: Vec<PathBuf>, want: impl Fn(Kind) -> bool) -> Result<Vec<(PathBuf, Kind)>> {
    let paths = if paths.is_empty() { default_dirs(game)? } else { paths };
    let mut out = Vec::new();
    for p in paths {
        let list = if p.is_dir() {
            super::game::entries(&p)?.into_iter().filter(|f| f.is_file()).collect()
        } else if p.is_file() {
            // 点名要的文件不认识就报错；目录里的别的文件（缩略图……）不是存档。
            if Kind::of(&p).is_none() {
                bail!(trf!("{} 不是引擎的存档文件名", "{} is not a save file name of this engine", p.display()));
            }
            vec![p]
        } else {
            bail!(trf!("找不到 {}", "Not found: {}", p.display()));
        };
        out.extend(list.into_iter().filter_map(|f| Kind::of(&f).filter(|k| want(*k)).map(|k| (f, k))));
    }
    Ok(out)
}

/// 存档目录名（Save / Save_chs …），用作输出子目录。
fn dir_name(path: &Path) -> String {
    path.parent().and_then(|p| p.file_name()).map_or_else(|| "save".to_owned(), |n| n.to_string_lossy().into_owned())
}

fn file_name(path: &Path) -> String {
    path.file_name().unwrap_or_default().to_string_lossy().into_owned()
}

/// 输出目录：没给 -o 时是 `default\<存档目录名>`；给了 -o 且来源不止一个文件夹时也分 `<存档目录名>` 子目录，免得 Save、Save_chs 互相覆盖。
fn target_dir(out: Option<&Path>, default: impl FnOnce() -> PathBuf, folder: &str, multi: bool) -> PathBuf {
    match out {
        Some(o) if multi => o.join(folder),
        Some(o) => o.to_path_buf(),
        None => default().join(folder),
    }
}

/// 来源文件分布在几个文件夹。
fn folder_count<'a>(files: impl IntoIterator<Item = &'a Path>) -> usize {
    let mut dirs: Vec<&Path> = files.into_iter().filter_map(Path::parent).collect();
    dirs.sort();
    dirs.dedup();
    dirs.len()
}

/// 本次已写出的文件；同一个文件写第二次就报错（不同来源撞名）。
#[derive(Default)]
struct Written(std::collections::HashSet<String>);

impl Written {
    fn claim(&mut self, target: &Path) -> Result<()> {
        if !self.0.insert(target.to_string_lossy().to_lowercase()) {
            bail!(trf!(
                "{} 本次已经写过一次，不同来源的文件撞名了；换个输出目录或分开处理",
                "{} was already written in this run (files from different sources collide); use another output folder or process them separately",
                target.display()
            ));
        }
        Ok(())
    }
}

pub fn run(game: &mut GameCtx, cmd: SaveCmd, task: &Task) -> Result<()> {
    let reading = match &cmd {
        SaveCmd::Info { encoding, .. } | SaveCmd::Export { encoding, .. } => codepage(encoding.as_ref())?,
        _ => None,
    };
    let mut ctx = Ctx::new(game, reading)?;
    // 解不出的字节：(文件, 处数, 编码)。
    let mut bad: Vec<(String, usize, Codepage)> = Vec::new();
    let mut note_bad = |f: &Path, n: usize, cp: Codepage| {
        if n > 0 {
            bad.push((file_name(f), n, cp));
        }
    };
    let mut written = Written::default();
    let bases: Vec<PathBuf> = game.bases().into_iter().map(Path::to_path_buf).collect();
    let bases: Vec<&Path> = bases.iter().map(PathBuf::as_path).collect();
    match cmd {
        SaveCmd::Info { paths, .. } => {
            let list = files(game, paths, |_| true)?;
            for (dir, files) in by_folder(&list) {
                let mut rows = Vec::with_capacity(files.len());
                for (f, kind) in &files {
                    let r = ctx.ensure_finfo(game, *kind).and_then(|()| crate::fsx::read(f)).and_then(|b| ctx.load(*kind, &b)).and_then(|l| {
                        let cp = ctx.file_cp(&l, reading)?;
                        note_bad(f, undecodable(&l, cp), cp);
                        ctx.summary(&l, cp)
                    });
                    let cols = match r {
                        Ok(c) => {
                            task.succeeded(1);
                            Ok(c)
                        }
                        Err(e) => {
                            task.item_failed(f.display(), &e)?;
                            Err(format!("{e:#}"))
                        }
                    };
                    rows.push(Row { kind: *kind, name: file_name(f), cols });
                }
                let head = Line::info(Cat::List, path(&dir, &bases)).full_path(&dir).value(folder_value(&rows));
                print_folder(head, &rows, task);
            }
            if list.is_empty() {
                task.warn(Cat::Skip, tr!("没有能识别的存档文件", "No recognized save files"));
            }
        }
        SaveCmd::Export { paths, out, .. } => {
            let list = files(game, paths, |_| true)?;
            let groups = by_folder(&list);
            let multi = groups.len() > 1;
            let mut exported = 0;
            for (dir, files) in groups {
                let folder = dir.file_name().map_or_else(|| "save".to_owned(), |n| n.to_string_lossy().into_owned());
                let dest = target_dir(out.as_deref(), || game.text_txt(Text::Save), &folder, multi);
                let mut rows = Vec::new();
                for (f, kind) in &files {
                    task.check()?;
                    let name = file_name(f);
                    // 一个文件解析失败：记下来，接着导出别的文件，最后汇总。
                    let r = (|| -> Result<Vec<String>> {
                        ctx.ensure_finfo(game, *kind)?;
                        let l = ctx.load(*kind, &crate::fsx::read(f)?).with_context(|| trf!("解析 {} 失败", "Failed to parse {}", f.display()))?;
                        let cp = ctx.file_cp(&l, reading)?;
                        note_bad(f, undecodable(&l, cp), cp);
                        let target = dest.join(format!("{}.toml", f.file_stem().unwrap_or_default().to_string_lossy()));
                        written.claim(&target)?;
                        ctx.prepare(game, *kind)?;
                        crate::fsx::write(&target, ctx.to_toml(&l, &name, cp)?.as_bytes())?;
                        ctx.summary(&l, cp)
                    })();
                    let cols = match r {
                        Ok(c) => {
                            task.succeeded(1);
                            exported += 1;
                            Ok(c)
                        }
                        Err(e) => {
                            task.item_failed(f.display(), &e)?;
                            Err(format!("{e:#}"))
                        }
                    };
                    rows.push(Row { kind: *kind, name, cols });
                }
                let head = Line::ok(Cat::Export, path(&dir, &bases)).to(&dest, &bases).value(folder_value(&rows));
                print_folder(head, &rows, task);
            }
            if list.is_empty() {
                task.warn(Cat::Skip, tr!("没有能识别的存档文件", "No recognized save files"));
            } else {
                task.total(Line::ok(Cat::Export, items(exported, "文件", "files")));
            }
        }
        SaveCmd::Import { paths, out, encoding } => {
            let forced = codepage(encoding.as_ref())?;
            let paths = if paths.is_empty() {
                vec![game.wk_dir(Text::Save, "", task)?]
            } else {
                paths.into_iter().map(|p| game.resolve_wk(Text::Save, p, task)).collect::<Result<_>>()?
            };
            let mut list = Vec::new();
            for p in paths {
                if p.is_dir() {
                    list.extend(walk(&p)?.into_iter().filter(|e| e.extension().is_some_and(|x| x.eq_ignore_ascii_case("toml"))));
                } else {
                    list.push(p);
                }
            }
            let multi = folder_count(list.iter().map(PathBuf::as_path)) > 1;
            // 先全部做好，有一个失败就一个都不写。
            let mut done = Vec::new();
            for t in &list {
                task.check()?;
                let r = (|| -> Result<(PathBuf, Vec<u8>, Kind, Vec<String>)> {
                    let text = crate::fsx::read_text(t)?;
                    let kind = Kind::of_toml(&text)?;
                    ctx.ensure_finfo(game, kind)?;
                    let l = ctx.parse_toml(kind, &text, forced)?;
                    let name = match kind {
                        Kind::Secret => "secret.ini".to_owned(),
                        Kind::Env => "env.ini".to_owned(),
                        Kind::Global => "global.ini".to_owned(),
                        Kind::Unread => "unread.ini".to_owned(),
                        Kind::Finfo => "finfo.ini".to_owned(),
                        Kind::Save => save_name(&text)?,
                    };
                    let target = target_dir(out.as_deref(), || game.dir(SAVE_OUT), &dir_name(t), multi).join(&name);
                    written.claim(&target)?;
                    // 概要只是给人看的，按写入的编码显示。
                    let shown = match kind {
                        Kind::Save | Kind::Env => match forced {
                            Some(cp) => cp,
                            None => crate::save::Doc::parse(&text)?.encoding("encoding")?,
                        },
                        _ => text::ENGINE,
                    };
                    let cols = ctx.summary(&l, shown)?;
                    Ok((target, ctx.build(&l)?, kind, cols))
                })();
                match r {
                    Ok(x) => done.push((t, x)),
                    Err(e) => task.item_failed(t.display(), &e)?,
                }
            }
            let failed = task.errors().len();
            if failed == 0 {
                let sep = tr!("，", ", ");
                let mut table = Table::new(&[tr!("种类", "Kind"), tr!("文件", "File"), tr!("写到", "Written to"), tr!("内容", "Contents")]);
                for (t, (target, bytes, kind, cols)) in &done {
                    crate::fsx::write(target, bytes)?;
                    let shown = if *kind == Kind::Save { format!("{}{sep}{}", cols[..3].join(sep), clip(&cols[3], 30)) } else { cols.join(sep) };
                    table.row([kind.label().to_owned(), file_name(t), path(target, &bases), shown]);
                }
                task.put(Group::new(Line::ok(Cat::Import, items(done.len(), "存档文件", "save files"))).with(table));
            } else {
                task.succeeded(done.len() as u64);
                task.error(Cat::Import, vnab_kit::cli::nothing_written(failed));
            }
        }
        SaveCmd::Unlock { paths, read, out } => {
            let list = files(game, paths, |k| k == Kind::Secret || (read && k == Kind::Unread))?;
            if !list.iter().any(|(_, k)| *k == Kind::Secret) {
                bail!(tr!("没有找到 secret.ini", "secret.ini not found"));
            }
            let layout = Layout::new(&ctx.params)?;
            let multi = folder_count(list.iter().map(|(f, _)| f.as_path())) > 1;
            let mut done = Vec::new();
            for (f, kind) in &list {
                task.check()?;
                let r = (|| -> Result<(PathBuf, Vec<u8>, String)> {
                    let bytes = crate::fsx::read(f)?;
                    let dir = target_dir(out.as_deref(), || game.dir(SAVE_OUT), &dir_name(f), multi);
                    let target = dir.join(file_name(f));
                    written.claim(&target)?;
                    if *kind == Kind::Secret {
                        let mut s = Secret::parse(&bytes)?;
                        layout.unlock_all(&mut s);
                        let ((_, n), (_, m)) = layout.counts(&s);
                        Ok((
                            target,
                            s.build(),
                            format!(
                                "{}{}",
                                trf!("解锁 CG {}", "unlocked {}", crate::cmd::qty(n, "张", "CGs")),
                                trf!("，回想 {}", ", {}", crate::cmd::qty(m, "段", "recollections"))
                            ),
                        ))
                    } else {
                        let mut u = Unread::parse(&bytes)?;
                        u.read_all();
                        Ok((target, u.build(), tr!("全部标成已读", "all marked as read").to_owned()))
                    }
                })();
                match r {
                    Ok(x) => done.push((f, x)),
                    Err(e) => task.item_failed(f.display(), &e)?,
                }
            }
            let failed = task.errors().len();
            if failed == 0 {
                for (f, (target, bytes, what)) in done {
                    crate::fsx::write(&target, &bytes)?;
                    task.put(Line::ok(Cat::Save, trf!("{}，{what}", "{}, {what}", path(f, &bases))).to(&target, &bases));
                }
            } else {
                task.succeeded(done.len() as u64);
                task.error(Cat::Save, vnab_kit::cli::nothing_written(failed));
            }
        }
    }
    if !bad.is_empty() {
        let mut cps: Vec<&str> = bad.iter().map(|(_, _, cp)| cp.name()).collect();
        cps.dedup();
        let n = bad.iter().map(|(_, n, _)| n).sum();
        let list: Vec<String> = bad.iter().map(|(f, n, _)| trf!("{f} {} 处", "{f} {}", count(*n))).collect();
        // 写回（save import）用同一编码时还原原字节；换编码时会因解不出的字节报错。
        undecodable_warning(task, n, &cps.join(tr!("，", ", ")), Back::SameEncoding, "--encoding", &list);
    }
    task.summary()
}

/// 存档 TOML 里记的原文件名（必须有，而且是引擎的存档文件名，不能带目录）。
fn save_name(text: &str) -> Result<String> {
    let doc = crate::save::Doc::parse(text)?;
    let name = doc.string("file", "name")?;
    if !is_save_name(&name.to_lowercase()) {
        bail!(trf!("[file] name = \"{name}\" 不是引擎的存档文件名", "[file] name = \"{name}\" is not a save file name of this engine"));
    }
    Ok(name.to_owned())
}

/// 递归列出目录下的文件。
fn walk(dir: &Path) -> Result<Vec<PathBuf>> {
    let mut out = Vec::new();
    for e in std::fs::read_dir(dir).with_context(|| trf!("无法读取目录 {}", "Can't read folder {}", dir.display()))? {
        let p = e?.path();
        if p.is_dir() {
            out.extend(walk(&p)?);
        } else {
            out.push(p);
        }
    }
    out.sort();
    Ok(out)
}

/// 资源浏览器用：把一个存档文件转成导出时的 TOML 文本、按这个编码解不出的字节数、用的编码。不认识的文件返回 None。
pub fn preview(game: &mut GameCtx, file_name: &str, bytes: &[u8], forced: Option<Codepage>) -> Option<Result<(String, usize, Codepage)>> {
    let kind = Kind::of(Path::new(file_name))?;
    Some((|| {
        let mut ctx = Ctx::new(game, forced)?;
        ctx.prepare(game, kind)?;
        let l = ctx.load(kind, bytes)?;
        let cp = ctx.file_cp(&l, forced)?;
        Ok((ctx.to_toml(&l, file_name, cp)?, undecodable(&l, cp), cp))
    })())
}

/// 资源浏览器用：存档 TOML → 文件字节（与 `save import` 相同；`forced` 指定写入编码时会经 `text::recode` 转码）。
pub fn rebuild(game: &mut GameCtx, text: &str, forced: Option<Codepage>) -> Result<Vec<u8>> {
    let kind = Kind::of_toml(text)?;
    let mut ctx = Ctx::new(game, None)?;
    ctx.ensure_finfo(game, kind)?;
    ctx.build(&ctx.parse_toml(kind, text, forced)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 存档文件名照引擎的格式串，不是“以 save 开头”就算。
    #[test]
    fn save_names() {
        for good in ["save0001_01.dat", "save12345_123.dat", "qsave00.dat", "asave07.dat", "SAVE0001_01.DAT"] {
            assert_eq!(Kind::of(Path::new(good)), Some(Kind::Save), "{good}");
        }
        for bad in ["save.dat", "savedata.dat", "save001_01.dat", "save0001_1.dat", "qsave1.dat", "save0001_01.bmp", "xsave00.dat"] {
            assert_eq!(Kind::of(Path::new(bad)), None, "{bad}");
        }
        assert_eq!(save_name("[file]\nname = \"save0001_01.dat\"\n").unwrap(), "save0001_01.dat");
        assert!(save_name("[file]\nname = \"..\\\\save0001_01.dat\"\n").is_err());
        assert!(save_name("[file]\nkind = \"save\"\n").is_err());
    }

    /// TOML 格式错误、不是导出的 TOML、不认识的种类：报错，不当成“别的文件”跳过。
    #[test]
    fn toml_kind() {
        assert_eq!(Kind::of_toml("[file]\nkind = \"env\"\n").unwrap(), Kind::Env);
        for bad in ["[file]\nkind = \"env\n", "x = 1\n", "[file]\nkind = \"zzz\"\n"] {
            assert!(Kind::of_toml(bad).is_err(), "{bad}");
        }
    }
}
