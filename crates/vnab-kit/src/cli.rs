//! 引擎命令行的骨架：`vnab <引擎> [通用选项] <命令>`。引擎只写自己的命令（clap 的 `Parser`）和说明的英文对照表，
//! 帮助、报错、语言、通用选项、线程数都在这里。
//!
//! 命令和参数的说明写在 clap 的 `///` 注释里（中文）；英文界面时按对照表换掉整棵命令树，
//! 表里缺了哪一条由 [`check`] 报出来。

use std::collections::{BTreeMap, HashMap};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail, ensure};
use clap::error::{ContextKind, ErrorKind};
use clap::{Arg, ArgAction, Args, Command, FromArgMatches};
use serde::{Deserialize, Serialize};
use vnab_core::encoding::Codepage;
use vnab_core::log::{Cat, Group, Line, Pairs, Table, count, items, noun, verb};
use vnab_core::text::width;
use vnab_core::{Task, i18n};

/// 一个引擎的命令行。
#[derive(Clone, Copy)]
pub struct Tool {
    /// 引擎 id。
    pub id: &'static str,
    /// 命令定义（`<Cli as clap::CommandFactory>::command`）。
    pub parser: fn() -> Command,
    /// 说明的中文 → 英文。比较时忽略空白（`///` 多行注释拼接时会插空格）。
    pub english: &'static [(&'static str, &'static str)],
    /// `-g` 的说明（中文、英文）。
    pub game: (&'static str, &'static str),
    /// 帮助里关于编码的一段（中文、英文）。
    pub encodings: (&'static str, &'static str),
}

/// 紧凑计数表达：中文用 `69 封包` / `12 345 成员`（量词由调用方给出，不额外加“个”），
/// 英文自动按数量选择单复数 `1 archive` / `69 archives`。
#[must_use]
pub fn qty(n: usize, zh_unit: &str, en_plural: &str) -> String {
    if i18n::zh() { format!("{} {zh_unit}", count(n)) } else { format!("{} {}", count(n), noun(n, en_plural)) }
}

/// 通用选项。
#[derive(Args, Debug, Clone)]
#[command(next_help_heading = "通用选项")]
pub struct Common {
    /// 游戏目录
    #[arg(short, long, global = true, value_name = "目录")]
    pub game: Option<PathBuf>,
    /// 工作目录，默认 <游戏目录>\workplace
    #[arg(short, long, global = true, value_name = "目录")]
    pub work: Option<PathBuf>,
    /// 并行线程数，默认等于 CPU 核数
    #[arg(short = 'j', long, global = true, value_name = "数量")]
    pub jobs: Option<usize>,
    /// 显示帮助
    #[arg(short, long, global = true, action = ArgAction::Help)]
    help: Option<bool>,
    /// 显示版本
    #[arg(short = 'V', long, action = ArgAction::Version)]
    version: Option<bool>,
}

impl Common {
    /// 在 `-j` 指定的线程数里执行（全局线程池只能设一次，所以这条命令用自己的）。
    pub fn run<R: Send>(&self, f: impl FnOnce() -> Result<R> + Send) -> Result<R> {
        match self.jobs {
            Some(n) => {
                let pool = rayon::ThreadPoolBuilder::new().num_threads(n.max(1)).build();
                pool.context(vnab_core::tr!("无法创建线程池", "cannot build the thread pool"))?.install(f)
            }
            None => f(),
        }
    }
}

/// `info` 子命令的通用选项。
#[derive(Args, Debug, Clone, Default)]
pub struct InfoArgs {
    /// 展开全部封包（默认只显示前 10 个）
    #[arg(long)]
    pub all: bool,
    /// 以结构化 TOML 输出完整游戏概览（含全部封包）到标准输出
    #[arg(long)]
    pub toml: bool,
}

fn is_zero_usize(v: &usize) -> bool {
    *v == 0
}

/// 游戏概览的一条键值事实（`info` 常规输出与 `--toml` 共用）。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct InfoFact {
    pub key: String,
    pub value: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub note: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub full: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub warn: bool,
}

impl InfoFact {
    #[must_use]
    pub fn new(key: impl Into<String>, value: impl Into<String>) -> Self {
        Self { key: key.into(), value: value.into(), ..Self::default() }
    }

    #[must_use]
    pub fn note(mut self, note: impl Into<String>) -> Self {
        self.note = note.into();
        self
    }

    #[must_use]
    pub fn full(mut self, full: impl Into<String>) -> Self {
        self.full = full.into();
        self
    }

    #[must_use]
    pub fn warn(mut self, warn: bool) -> Self {
        self.warn = warn;
        self
    }
}

/// 游戏概览中的一个封包条目（`info` 常规输出与 `--toml` 共用）。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct InfoArchive {
    pub path: String,
    pub members: usize,
    #[serde(default, skip_serializing_if = "is_zero_usize")]
    pub updated: usize,
    pub size: u64,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub encryption: String,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub extra: BTreeMap<String, String>,
}

/// 类型化、语言中立的游戏概览报告：常规模式输出 `Pairs` + `Group`，`--toml` 模式经 `toml::to_string_pretty` 输出完整 TOML 到 `task.stdout`。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct InfoReport {
    pub engine: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub title: String,
    pub game_dir: PathBuf,
    pub work_dir: PathBuf,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub facts: Vec<InfoFact>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub archives: Vec<InfoArchive>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
    /// 常规模式封包表的额外列：`(archive.extra 键, 列头, 是否右对齐)`。
    #[serde(skip)]
    pub extra_columns: Vec<(String, String, bool)>,
}

impl InfoReport {
    /// 按 `args` 输出概览：
    /// - `args.toml`：把完整结构化 TOML（始终含全量封包）写入 `task.stdout`；
    /// - 常规模式：输出 `Pairs` 键值块、封包汇总 `Group`（`args.all` 时 `.all().open()`）、警告与合计行。
    pub fn emit(&self, args: &InfoArgs, task: &Task) -> Result<()> {
        if self.emit_without_total(args, task)? {
            return Ok(());
        }
        self.emit_total(task);
        Ok(())
    }

    /// 输出 `Pairs`、封包表与警告，但不写合计行；返回 `true` 表示已按 `--toml` 写出到 `stdout`（调用方可直接返回）。
    pub fn emit_without_total(&self, args: &InfoArgs, task: &Task) -> Result<bool> {
        if args.toml {
            let text = toml::to_string_pretty(self).context(vnab_core::tr!("游戏概览无法序列化为 TOML", "cannot serialize game info as TOML"))?;
            task.stdout(&text);
            return Ok(true);
        }
        let title = if self.title.is_empty() {
            self.game_dir.file_name().map_or_else(|| self.game_dir.display().to_string(), |n| n.to_string_lossy().into_owned())
        } else {
            self.title.clone()
        };
        let mut kv = Pairs::new(title);
        game_dirs(&mut kv, &self.game_dir, &self.work_dir);
        for f in &self.facts {
            let p = kv.note(f.key.clone(), f.value.clone(), f.note.clone());
            p.full.clone_from(&f.full);
            p.warn = f.warn;
        }
        task.put(kv);

        if !self.archives.is_empty() {
            let has_update = self.archives.iter().any(|a| a.updated > 0);
            let has_crypt = self.archives.iter().any(|a| !a.encryption.is_empty());
            let mut cols: Vec<String> = vec![vnab_core::tr!("封包", "Archive").to_owned(), vnab_core::tr!("成员>", "Members>").to_owned()];
            if has_update {
                cols.push("update>".to_owned());
            }
            cols.push(vnab_core::tr!("大小>", "Size>").to_owned());
            if has_crypt {
                cols.push(vnab_core::tr!("加密", "Encryption").to_owned());
            }
            for (_, label, right) in &self.extra_columns {
                cols.push(if *right { format!("{label}>") } else { label.clone() });
            }
            let mut table = Table::new(&cols);
            for a in &self.archives {
                let broken = a.members == 0 && a.size == 0 && a.extra.contains_key("error");
                let mut row = vec![a.path.clone(), if broken { String::new() } else { count(a.members) }];
                if has_update {
                    row.push(if broken { String::new() } else { count(a.updated) });
                }
                row.push(if broken { String::new() } else { size(a.size) });
                if has_crypt {
                    row.push(a.encryption.clone());
                }
                for (k, _, _) in &self.extra_columns {
                    row.push(a.extra.get(k).cloned().unwrap_or_default());
                }
                table.row(row);
            }
            let members: usize = self.archives.iter().map(|a| a.members).sum();
            let updated: usize = self.archives.iter().map(|a| a.updated).sum();
            let mut head = vnab_core::trf!("读取 {}", "Read {}", items(self.archives.len(), "封包", "archives"));
            if updated > 0 {
                let u = items(updated, "成员", "members");
                head += &if i18n::zh() { format!("，其中 {u}有 update") } else { format!(", {u} {} an update", verb(updated, "has", "have")) };
            }
            let mut group = Group::new(Line::info(Cat::Read, head).value(items(members, "成员", "members"))).with(table);
            if args.all {
                group = group.all().open();
            }
            task.put(group);
        }
        for w in &self.warnings {
            task.put(Line::warn(Cat::Read, w.clone()));
        }
        Ok(false)
    }

    /// 输出常规模式的 `Overview` 合计行。
    pub fn emit_total(&self, task: &Task) {
        let readable = self.archives.iter().filter(|a| !a.extra.contains_key("error")).count();
        let members: usize = self.archives.iter().map(|a| a.members).sum();
        task.total(Line::ok(Cat::Overview, vnab_core::trf!("{}，{}", "{}, {}", items(readable, "封包", "archives"), items(members, "成员", "members"))));
    }
}

/// 各引擎都有的说明。
const ENGLISH: &[(&str, &str)] = &[
    ("目录", "DIR"),
    ("数量", "N"),
    ("编码", "ENCODING"),
    ("成员", "MEMBER"),
    ("封包", "ARCHIVE"),
    ("参数", "Arguments"),
    ("命令", "Commands"),
    ("选项", "Options"),
    ("通用选项", "Global options"),
    ("工作目录，默认 <游戏目录>\\workplace", "Work directory, default <game dir>\\workplace"),
    ("并行线程数，默认等于 CPU 核数", "Number of parallel threads, default = number of CPU cores"),
    ("显示帮助", "Show help"),
    ("显示版本", "Show version"),
    ("展开全部封包（默认只显示前 10 个）", "Show every archive instead of only the first 10"),
    ("以结构化 TOML 输出完整游戏概览（含全部封包）到标准输出", "Print the full game overview as structured TOML (including every archive) to stdout"),
];

/// 位置参数的名字（clap 默认用字段名大写，如 ARCS）。
fn positional_name(id: &str) -> &'static str {
    match id {
        "arcs" | "arc" => vnab_core::tr!("封包", "ARCHIVE"),
        "input" => vnab_core::tr!("输入", "INPUT"),
        "paths" => vnab_core::tr!("路径", "PATH"),
        "dirs" | "dir" => vnab_core::tr!("目录", "DIR"),
        "files" => vnab_core::tr!("文件", "FILE"),
        "orig" => vnab_core::tr!("原图", "ORIG"),
        "text" => vnab_core::tr!("译文", "TEXT"),
        "roots" => vnab_core::tr!("游戏目录", "GAME_DIR"),
        "out" => vnab_core::tr!("输出", "OUT"),
        _ => vnab_core::tr!("参数", "ARG"),
    }
}

/// clap 用法行里剩下的英文换成中文（英文界面只去掉 .exe）。
fn localize_text(s: &str) -> String {
    let s = s.replace("vnab.exe", "vnab");
    if i18n::zh() { s.replace("[OPTIONS]", "[选项]").replace("<COMMAND>", "<命令>").replace("[COMMAND]", "[命令]") } else { s }
}

/// 把 clap 的报错换成当前界面语言的说法。
fn explain(e: &clap::Error) -> String {
    let ctx = |k| e.get(k).map(|v| v.to_string()).unwrap_or_default();
    match e.kind() {
        ErrorKind::MissingRequiredArgument => vnab_core::trf!("缺少参数：{}", "Missing argument: {}", ctx(ContextKind::InvalidArg)),
        ErrorKind::UnknownArgument => vnab_core::trf!("未知参数：{}", "Unknown argument: {}", ctx(ContextKind::InvalidArg)),
        ErrorKind::InvalidSubcommand => vnab_core::trf!("未知命令：{}", "Unknown command: {}", ctx(ContextKind::InvalidSubcommand)),
        ErrorKind::InvalidValue => {
            vnab_core::trf!("参数 {0} 的值“{1}”不对", "Invalid value \"{1}\" for {0}", ctx(ContextKind::InvalidArg), ctx(ContextKind::InvalidValue))
        }
        ErrorKind::ValueValidation => {
            let base = vnab_core::trf!("参数 {0} 的值“{1}”不对", "Invalid value \"{1}\" for {0}", ctx(ContextKind::InvalidArg), ctx(ContextKind::InvalidValue));
            match std::error::Error::source(e) {
                Some(src) => format!("{base}{}{src}", vnab_core::tr!("：", ": ")),
                None => base,
            }
        }
        ErrorKind::MissingSubcommand | ErrorKind::DisplayHelpOnMissingArgumentOrSubcommand => vnab_core::tr!("缺少子命令", "Missing subcommand").to_owned(),
        ErrorKind::TooManyValues | ErrorKind::ArgumentConflict => {
            vnab_core::trf!("参数冲突或过多：{}", "Conflicting or too many arguments: {}", ctx(ContextKind::InvalidArg))
        }
        _ => e.to_string(),
    }
}

/// 给所有子命令套上帮助模板，参数分组标题按界面语言。
fn localize(cmd: Command) -> Command {
    let template = vnab_core::tr!("{about}\n\n用法：{usage}\n\n{all-args}{after-help}", "{about}\n\nUsage: {usage}\n\n{all-args}{after-help}");
    let cmd = cmd
        .help_template(template)
        .disable_help_flag(true)
        .disable_version_flag(true)
        .disable_help_subcommand(true)
        .subcommand_help_heading(vnab_core::tr!("命令", "Commands"))
        .mut_args(|a| {
            if a.get_help_heading().is_some() {
                a
            } else if a.is_positional() {
                let named = a.get_value_names().and_then(|v| v.first()).is_some_and(|v| *v != a.get_id().as_str().to_uppercase());
                let name = positional_name(a.get_id().as_str());
                let a = a.help_heading(vnab_core::tr!("参数", "Arguments"));
                if named { a } else { a.value_name(name) }
            } else {
                a.help_heading(vnab_core::tr!("选项", "Options"))
            }
        });
    let names: Vec<String> = cmd.get_subcommands().map(|s| s.get_name().to_owned()).collect();
    names.iter().fold(cmd, |cmd, name| cmd.mut_subcommand(name, localize))
}

/// 一个参数的写法：`-w, --work <目录>`、`[封包]...`。
fn flag(a: &Arg) -> String {
    let value = || {
        a.get_value_names()
            .and_then(|v| v.first())
            .map(|v| v.to_string())
            // clap 的默认值名是字段名大写；中文界面换成中文名，英文界面照用。
            .filter(|v| !i18n::zh() || *v != a.get_id().as_str().to_uppercase())
            .unwrap_or_else(|| positional_name(a.get_id().as_str()).to_owned())
    };
    if a.is_positional() {
        let many = if matches!(a.get_action(), ArgAction::Append) { "..." } else { "" };
        return if a.is_required_set() { format!("<{}>{many}", value()) } else { format!("[{}]{many}", value()) };
    }
    let mut s = match (a.get_short(), a.get_long()) {
        (Some(c), Some(l)) => format!("-{c}, --{l}"),
        (None, Some(l)) => format!("    --{l}"),
        (Some(c), None) => format!("-{c}"),
        (None, None) => String::new(),
    };
    if a.get_action().takes_values() {
        let optional = matches!(a.get_num_args(), Some(r) if r.min_values() == 0);
        s += &if optional { format!(" [{}]", value()) } else { format!(" <{}>", value()) };
    }
    s
}

fn help_of(a: &Arg) -> String {
    let mut h = a.get_help().map(|h| h.to_string()).unwrap_or_default();
    let defaults: Vec<String> = a.get_default_values().iter().map(|v| v.to_string_lossy().into_owned()).collect();
    let said = |d: &String| ["默认 {}", "{}（默认", "default {}", "{} (default"].iter().any(|p| h.contains(&p.replace("{}", d)));
    if !defaults.is_empty() && a.get_action().takes_values() && !defaults.iter().any(said) {
        let d = defaults.join(", ");
        h.push_str(&vnab_core::trf!("（默认 {d}）", " (default {d})"));
    }
    h
}

/// 列出参数，说明对齐到同一列。
fn args(out: &mut String, list: &[&Arg], indent: usize) {
    let w = list.iter().map(|a| width(&flag(a))).max().unwrap_or(0).min(30);
    for a in list {
        let f = flag(a);
        let pad = w.saturating_sub(width(&f));
        let _ = writeln!(out, "{}{f}{}  {}", " ".repeat(indent), " ".repeat(pad), help_of(a));
    }
}

fn own_args(cmd: &Command) -> Vec<&Arg> {
    cmd.get_arguments().filter(|a| !a.is_global_set() && !a.is_hide_set() && a.get_id() != "help" && a.get_id() != "version").collect()
}

fn about(cmd: &Command) -> String {
    cmd.get_about().map(|a| a.to_string()).unwrap_or_default()
}

fn strip_ws(s: &str) -> String {
    s.chars().filter(|c| !c.is_whitespace()).collect()
}

fn translate_cmd(map: &HashMap<String, &'static str>, mut cmd: Command) -> Command {
    let en = |s: &str| map.get(&strip_ws(s)).copied();
    let english_of = |s: &str| en(s).map_or_else(|| s.to_owned(), str::to_owned);
    if let Some(a) = cmd.get_about().map(|a| english_of(&a.to_string())) {
        cmd = cmd.about(a);
    }
    if let Some(a) = cmd.get_long_about().map(|a| english_of(&a.to_string())) {
        cmd = cmd.long_about(a);
    }
    if let Some(a) = cmd.get_after_help().map(|a| english_of(&a.to_string())) {
        cmd = cmd.after_help(a);
    }
    if let Some(h) = cmd.get_subcommand_help_heading().and_then(en) {
        cmd = cmd.subcommand_help_heading(h);
    }
    cmd = cmd.mut_args(|mut a| {
        if let Some(h) = a.get_help().map(|h| english_of(&h.to_string())) {
            a = a.help(h);
        }
        if let Some(h) = a.get_long_help().map(|h| english_of(&h.to_string())) {
            a = a.long_help(h);
        }
        if let Some(h) = a.get_help_heading().and_then(en) {
            a = a.help_heading(h);
        }
        // 值名、分组标题只能是 &'static str：表里全有才换。
        if let Some(v) = a.get_value_names().and_then(|v| v.iter().map(|n| en(n)).collect::<Option<Vec<_>>>()) {
            a = a.value_names(v);
        }
        a
    });
    let names: Vec<String> = cmd.get_subcommands().map(|s| s.get_name().to_owned()).collect();
    names.iter().fold(cmd, |cmd, name| cmd.mut_subcommand(name, |c| translate_cmd(map, c)))
}

fn option_takes_value(root: &Command, cur: &Command, flag: &str) -> bool {
    if flag.contains('=') {
        return false;
    }
    let find = |cmd: &Command| -> bool {
        if let Some(long) = flag.strip_prefix("--") {
            cmd.get_arguments().any(|a| a.get_long() == Some(long) && a.get_action().takes_values())
        } else if let Some(short_str) = flag.strip_prefix('-')
            && short_str.chars().count() == 1
            && let Some(ch) = short_str.chars().next()
        {
            cmd.get_arguments().any(|a| a.get_short() == Some(ch) && a.get_action().takes_values())
        } else {
            false
        }
    };
    find(cur) || find(root)
}

impl Tool {
    /// 命令的写法：`vnab krkr`。
    fn name(&self) -> String {
        format!("vnab {}", self.id)
    }

    /// 预建去空白中文 → 英文对照表，避免整棵命令树翻译退化为 O(N²)。
    fn english_map(&self) -> HashMap<String, &'static str> {
        let mut map = HashMap::with_capacity(self.english.len() + ENGLISH.len() + crate::l2d::ENGLISH.len());
        for &(zh, en) in self.english.iter().chain(ENGLISH).chain(crate::l2d::ENGLISH) {
            map.entry(strip_ws(zh)).or_insert(en);
        }
        map
    }

    /// 把整棵命令树的说明、值名、分组标题换成英文。
    fn translate(&self, cmd: Command) -> Command {
        let map = self.english_map();
        translate_cmd(&map, cmd)
    }

    /// 套好帮助的命令定义，按界面语言。
    pub fn command(&self) -> Command {
        let name = self.name();
        let after = vnab_core::trf!(
            "\n不带任何参数运行 vnab 进入交互菜单。每个命令都可以加 -h 看用法，例如：{name} info -h",
            "\nRun vnab without arguments for the interactive menu. Every command accepts -h for its usage, e.g. {name} info -h"
        );
        let game = vnab_core::tr!(self.game.0, self.game.1);
        let cmd = localize((self.parser)()).name(self.id).bin_name(name).version(env!("CARGO_PKG_VERSION")).after_help(after);
        let cmd = if i18n::zh() { cmd } else { self.translate(cmd) };
        cmd.mut_args(|a| if a.get_id() == "game" { a.help(game) } else { a })
    }

    /// 解析一条命令行（引擎 id 之后的参数）。
    pub fn parse<C: FromArgMatches>(&self, args: &[String]) -> Result<C, clap::Error> {
        let matches = self.command().try_get_matches_from(std::iter::once(self.name()).chain(args.iter().cloned()))?;
        C::from_arg_matches(&matches)
    }

    /// 解析；要看帮助、版本的把文字交给 `task`，给 None。
    pub fn open<C: FromArgMatches>(&self, args: &[String], task: &Task) -> Result<Option<C>> {
        if args.is_empty() || matches!(args, [a] if matches!(a.as_str(), "-h" | "--help" | "help" | "/?")) {
            task.lines(&self.help());
            return Ok(None);
        }
        match self.parse(args) {
            Ok(c) => Ok(Some(c)),
            Err(e) => match e.kind() {
                ErrorKind::DisplayVersion => {
                    task.lines(&localize_text(&e.render().to_string()));
                    Ok(None)
                }
                ErrorKind::DisplayHelp | ErrorKind::DisplayHelpOnMissingArgumentOrSubcommand => {
                    let text = self.help_for(args);
                    task.lines(&text.unwrap_or_else(|| localize_text(&e.render().to_string())));
                    Ok(None)
                }
                _ => {
                    let name = self.name();
                    let hint = vnab_core::trf!("用 {name} -h 或 {name} <命令> -h 查看用法", "See {name} -h or {name} <command> -h for usage");
                    bail!("{}\n{hint}", explain(&e))
                }
            },
        }
    }

    /// 按参数里出现的命令找到对应层级的帮助（跳过带值选项的值，避免 `-g info -h` 误判成 `info` 子命令）。
    fn help_for(&self, args: &[String]) -> Option<String> {
        let cmd = self.command();
        let mut c = &cmd;
        let mut path = Vec::new();
        let mut skip_next = false;
        for a in args {
            if skip_next {
                skip_next = false;
                continue;
            }
            if a == "--" {
                break;
            }
            if a.starts_with('-') && a.len() > 1 {
                skip_next = option_takes_value(&cmd, c, a);
                continue;
            }
            if let Some(s) = c.find_subcommand(a) {
                path.push(a.as_str());
                c = s;
            }
        }
        if path.is_empty() { Some(self.help()) } else { self.help_of(&path) }
    }

    /// 递归写出一个命令下所有叶子命令及其参数。
    fn leaves(&self, out: &mut String, cmd: &Command, path: &str) {
        for sub in cmd.get_subcommands() {
            let p = format!("{path} {}", sub.get_name());
            if sub.has_subcommands() {
                self.leaves(out, sub, &p);
                continue;
            }
            let _ = writeln!(out, "  {} {p}  {}", self.name(), about(sub));
            args(out, &own_args(sub), 6);
            out.push('\n');
        }
    }

    /// 所有命令和它们的参数。
    pub fn help(&self) -> String {
        let (cmd, name) = (self.command(), self.name());
        let usage = [
            ("vnab".to_owned(), vnab_core::tr!("不带参数：进入交互菜单", "no arguments: interactive menu")),
            (
                vnab_core::trf!("{name} [通用选项] <命令> ...", "{name} [GLOBAL OPTIONS] <COMMAND> ..."),
                vnab_core::tr!("直接执行一个命令", "run one command directly"),
            ),
            (vnab_core::trf!("{name} <命令> -h", "{name} <COMMAND> -h"), vnab_core::tr!("只看某个命令的用法", "usage of one command")),
        ];
        let w = usage.iter().map(|u| width(&u.0)).max().unwrap_or(0);
        let mut out = format!("{}\n\n{}\n", about(&cmd), vnab_core::tr!("用法", "Usage"));
        for (form, what) in &usage {
            let _ = writeln!(out, "  {form}{}   {what}", " ".repeat(w.saturating_sub(width(form))));
        }
        let _ = writeln!(out, "\n{}", vnab_core::tr!("通用选项（放在任何命令后面都可以）", "Global options (allowed after any command)"));
        let globals: Vec<&Arg> = cmd.get_arguments().filter(|a| a.get_id() != "version").collect();
        args(&mut out, &globals, 2);
        let _ = writeln!(out, "\n{}", vnab_core::tr!(self.encodings.0, self.encodings.1));
        for sub in cmd.get_subcommands() {
            let _ = writeln!(out, "\n▌ {}  {}", sub.get_name(), about(sub));
            if sub.has_subcommands() {
                self.leaves(&mut out, sub, sub.get_name());
            } else {
                let _ = writeln!(out, "  {name} {}", sub.get_name());
                args(&mut out, &own_args(sub), 6);
            }
        }
        out.trim_end().to_owned()
    }

    /// 某个命令（如 ["msg", "import"]）的帮助。
    pub fn help_of(&self, path: &[&str]) -> Option<String> {
        let cmd = self.command();
        let mut c = &cmd;
        for p in path {
            c = c.find_subcommand(p)?;
        }
        let mut out = format!("{} {}  {}\n", self.name(), path.join(" "), about(c));
        if c.has_subcommands() {
            self.leaves(&mut out, c, &path.join(" "));
            return Some(out.trim_end().to_owned());
        }
        let list = own_args(c);
        if list.is_empty() {
            let _ = writeln!(out, "  {}", vnab_core::tr!("没有额外参数", "No extra arguments"));
        } else {
            args(&mut out, &list, 2);
        }
        out += vnab_core::tr!(
            "  另外可加通用选项 -g 游戏目录、-w 工作目录、-j 线程数；编码可写名字、WHATWG 标签或代码页号（cp932 / gbk / utf-8 / 936……）",
            "  Global options also apply: -g game directory, -w work directory, -j threads; encodings by name, WHATWG label or code page number (cp932 / gbk / utf-8 / 936...)"
        );
        Some(out)
    }
}

/// 读取编码：`auto` 为自动判断（None）。
pub fn read_encoding(s: &str) -> Result<Option<Codepage>> {
    if s.eq_ignore_ascii_case("auto") { Ok(None) } else { Codepage::parse(s).map(Some) }
}

/// 计时器。
#[derive(Debug, Clone, Copy)]
pub struct Timer(std::time::Instant);

impl Timer {
    #[must_use]
    pub fn start() -> Self {
        Self(std::time::Instant::now())
    }

    pub fn secs(&self) -> f64 {
        self.0.elapsed().as_secs_f64()
    }

    /// 用时：`2.9 s`（[`vnab_core::log::secs`]），写在右侧值里。
    pub fn elapsed(&self) -> String {
        vnab_core::log::secs(self.secs())
    }
}

/// 字节数：`12.3 MB`（`vnab_core::log::size`）。
pub use vnab_core::log::size;

/// 解不出的字节写回时怎么办：照引擎写回代码的真实行为选，不能凭印象。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Back {
    /// 写回时 `{\xHH}` 还原成原来的字节：不影响写回。
    Restored,
    /// 写回时遇到 `{\xHH}` 报错：要换读取编码重新导出。
    Refused,
    /// 写回编码不变时还原成原字节；换写回编码时这些字节换不过去、报错。
    SameEncoding,
}

/// 编码警告：`n` 处字节按 `cp` 解不出、写成了 `{\xHH}`；`items` 是明细（哪个文件几处），
/// `option` 是指定读取编码的选项。
pub fn undecodable<S: AsRef<str>>(task: &Task, n: usize, cp: &str, back: Back, option: &str, items: &[S]) {
    task.warn_list(Cat::Encoding, undecodable_text(n, cp, back, option), items);
}

/// [`undecodable`] 的那一句话（预览的附注也用它，说法一样）。
#[must_use]
pub fn undecodable_text(n: usize, cp: &str, back: Back, option: &str) -> String {
    let count_str = count(n);
    let bytes = noun(n, "bytes");
    let are = verb(n, "is", "are");
    let were = verb(n, "was", "were");
    let them = verb(n, "it", "them");
    match back {
        Back::Restored => vnab_core::trf!(
            "{count_str} 处字节不是 {cp}，写成了 {{\\xHH}} — 写回时还原成原字节，不影响写回",
            "{count_str} {bytes} {are} not {cp} and {were} written as {{\\xHH}} — restored on write-back, nothing is lost"
        ),
        Back::Refused => vnab_core::trf!(
            "{count_str} 处字节不是 {cp}，写成了 {{\\xHH}} — 写回时会报错，用 {option} 指定读取编码重新导出",
            "{count_str} {bytes} {are} not {cp} and {were} written as {{\\xHH}} — write-back refuses {them}; give the input encoding with {option} and export again"
        ),
        Back::SameEncoding => vnab_core::trf!(
            "{count_str} 处字节不是 {cp}，写成了 {{\\xHH}} — 写回编码不变时还原成原字节，换写回编码会报错，那时先用 {option} 指定对的读取编码重新导出",
            "{count_str} {bytes} {are} not {cp} and {were} written as {{\\xHH}} — restored when the write encoding stays the same; another write encoding refuses {them}, then export again with the right {option}"
        ),
    }
}

/// 写回类命令有失败、什么都没写时的那一句：`N 项失败，什么都没写`（错误级别，类别是回封 / 导入 / 回编）。
#[must_use]
pub fn nothing_written(failed: usize) -> String {
    vnab_core::trf!("{} 项失败，什么都没写", "{} failed, nothing was written", vnab_core::log::count(failed))
}

/// 概览键值块开头的两行（各引擎一样）：游戏目录写目录名，工作目录写相对游戏目录的路径（还没建的说一声），全路径进 `full`。
pub fn game_dirs(kv: &mut vnab_core::log::Pairs, root: &Path, work: &Path) {
    let name = root.file_name().map_or_else(|| root.display().to_string(), |n| n.to_string_lossy().into_owned());
    kv.add(vnab_core::tr!("游戏目录", "Game folder"), name).full = root.display().to_string();
    let shown = vnab_core::log::path(work, &[root]);
    let shown = if work.is_dir() {
        shown
    } else {
        vnab_core::trf!("{shown} — 还没建，第一次导出时建", "{shown} — not created yet, made on the first export")
    };
    kv.add(vnab_core::tr!("工作目录", "Work folder"), shown).full = work.display().to_string();
}

/// 用这个程序自己打开立绘查看器（`vnab gui --viewer <游戏目录>`），不等它结束。
/// `work` 非 None 时透传 `-w <工作目录>`；`orig`：只看原图（`pic viewer --orig`；默认 `pic\new` 里有汉化图时显示它），
/// 只对那个查看器进程有效（[`vnab_core::workplace::ORIG_ENV`]）。
pub fn viewer(root: &Path, work: Option<&Path>, orig: bool, task: &Task) -> Result<()> {
    let env: &[(&str, &str)] = if orig { &[(vnab_core::workplace::ORIG_ENV, "1")] } else { &[] };
    let exe = std::env::current_exe().context(vnab_core::tr!("找不到程序自身的路径", "cannot locate the running program"))?;
    let null = std::process::Stdio::null;
    let mut cmd = std::process::Command::new(&exe);
    cmd.arg("gui").arg("--viewer").arg(root);
    if let Some(w) = work {
        cmd.arg("-w").arg(w);
    }
    cmd.envs(env.iter().copied()).stdin(null()).stdout(null()).stderr(null());
    cmd.spawn().with_context(|| vnab_core::trf!("启动立绘查看器失败：{}", "cannot start the character viewer: {}", exe.display()))?;
    let name = root.file_name().map_or_else(|| root.display().to_string(), |n| n.to_string_lossy().into_owned());
    task.put(Line::ok(Cat::Viewer, vnab_core::trf!("启动 {name} 的立绘查看器", "Launch the character viewer for {name}")).full(root.display().to_string()));
    Ok(())
}

/// 命令树里每个叶子命令（`pak list`……）和它自己的长选项。
fn leaf_commands(cmd: &Command, path: &str, out: &mut Vec<(String, Vec<String>)>) {
    for sub in cmd.get_subcommands() {
        let p = if path.is_empty() { sub.get_name().to_owned() } else { format!("{path} {}", sub.get_name()) };
        if sub.has_subcommands() {
            leaf_commands(sub, &p, out);
        } else {
            out.push((p, own_args(sub).iter().filter_map(|a| a.get_long()).map(|l| format!("--{l}")).collect()));
        }
    }
}

/// 中日韩文字（汉字、假名、全角标点）。
fn has_cjk(s: &str) -> bool {
    s.chars().any(|c| matches!(c, '\u{3000}'..='\u{30FF}' | '\u{3400}'..='\u{9FFF}' | '\u{FF00}'..='\u{FFEF}'))
}

/// 每个引擎都有的命令，名字一样。
const COMMANDS: [&str; 15] = [
    "info",
    "pak list",
    "pak extract",
    "pak pack",
    "scr export",
    "scr import",
    "msg export",
    "msg import",
    "pic export",
    "pic convert",
    "pic import",
    "pic gallery",
    "pic viewer",
    "save export",
    "save import",
];

/// 递归检查整棵命令树：所有子命令和参数禁止存在任何旧别名。
fn check_no_aliases(cmd: &Command, path: &str) -> Result<()> {
    let cmd_aliases: Vec<&str> = cmd.get_all_aliases().collect();
    ensure!(cmd_aliases.is_empty(), "command {path:?} must not have aliases: {cmd_aliases:?}");
    let short_cmd_aliases: Vec<char> = cmd.get_all_short_flag_aliases().collect();
    ensure!(short_cmd_aliases.is_empty(), "command {path:?} must not have short flag aliases: {short_cmd_aliases:?}");
    for a in cmd.get_arguments() {
        let arg_aliases: Vec<&str> = a.get_all_aliases().unwrap_or_default();
        ensure!(arg_aliases.is_empty(), "arg {:?} of command {path:?} must not have aliases: {arg_aliases:?}", a.get_id());
        let short_aliases: Vec<char> = a.get_all_short_aliases().unwrap_or_default();
        ensure!(short_aliases.is_empty(), "arg {:?} of command {path:?} must not have short aliases: {short_aliases:?}", a.get_id());
    }
    for sub in cmd.get_subcommands() {
        let next = if path.is_empty() { sub.get_name().to_owned() } else { format!("{path} {}", sub.get_name()) };
        check_no_aliases(sub, &next)?;
    }
    Ok(())
}

/// 测试用：各引擎都有的命令都在；命令与参数没有任何旧别名；`info` 具备 `--all` / `--toml`；命令定义没有错；帮助里列出了全部命令和参数，两种语言都是；英文界面一个中文字都没有；菜单项都是真的命令。
/// 会切换界面语言，调用的测试自己排队。
pub fn check(tool: &Tool, menu: fn() -> Vec<vnab_core::engine::MenuEntry>) -> Result<()> {
    let cmd = tool.command();
    let mut list = Vec::new();
    leaf_commands(&cmd, "", &mut list);
    let missing: Vec<&str> = COMMANDS.into_iter().filter(|c| !list.iter().any(|x| x.0 == *c)).collect();
    ensure!(missing.is_empty(), "missing commands: {missing:?}");
    let info_opts = list.iter().find(|x| x.0 == "info").map(|x| x.1.as_slice()).unwrap_or_default();
    for flag in ["--all", "--toml"] {
        ensure!(info_opts.iter().any(|o| o == flag), "info command is missing {flag}");
    }
    consistent(tool, menu)
}

fn consistent(tool: &Tool, menu: fn() -> Vec<vnab_core::engine::MenuEntry>) -> Result<()> {
    [true, false].into_iter().try_for_each(|zh| i18n::with_zh(zh, || check_language(tool, zh, &menu())))
}

fn check_language(tool: &Tool, zh: bool, menu: &[vnab_core::engine::MenuEntry]) -> Result<()> {
    let (cmd, text) = (tool.command(), tool.help());
    cmd.clone().debug_assert();
    check_no_aliases(&cmd, "")?;
    let mut list = Vec::new();
    leaf_commands(&cmd, "", &mut list);
    ensure!(!list.is_empty(), "no commands");
    for (path, longs) in &list {
        let line = format!("{} {path}", tool.name());
        ensure!(text.contains(&format!("{line} ")) || text.contains(&format!("{line}\n")) || text.ends_with(&line), "{zh}: {path} is not in the help");
        let parts: Vec<&str> = path.split(' ').collect();
        let one = tool.help_of(&parts).with_context(|| path.clone())?;
        for l in longs {
            ensure!(text.contains(l.as_str()) && one.contains(l.as_str()), "{zh}: {path} {l} is not in the help");
        }
        ensure!(zh || !has_cjk(&one), "{path} -h: {one}");
        // clap 自己渲染的帮助也是英文。
        let mut c = cmd.clone();
        let found = parts.iter().try_fold(&mut c, |c, p| c.find_subcommand_mut(p)).with_context(|| path.clone())?;
        let rendered = found.render_help().to_string();
        ensure!(zh || !has_cjk(&rendered), "{path}: {rendered}");
    }
    for g in ["--game", "--work", "--jobs", "--help"] {
        ensure!(text.contains(g), "{zh}: {g}");
    }
    let bad: Vec<&str> = text.lines().filter(|l| !zh && has_cjk(l)).collect();
    ensure!(bad.is_empty(), "Chinese in the English help: {bad:#?}");
    for m in menu {
        let path: Vec<&str> = m.args.iter().map(String::as_str).take_while(|a| !a.starts_with('-')).collect();
        ensure!(tool.help_of(&path).is_some(), "menu entry {:?} is not a command", m.args);
        for a in answers(m) {
            let args = std::iter::once(tool.name()).chain(["-g".to_owned(), "G".to_owned()]).chain(m.args.iter().cloned()).chain(a);
            let args: Vec<String> = args.collect();
            cmd.clone().try_get_matches_from(&args).with_context(|| format!("{args:?}"))?;
        }
        ensure!(zh || !has_cjk(&format!("{}{}{}", m.group, m.title, m.note)), "menu entry {:?} is not translated", m.args);
    }
    Ok(())
}

/// 一个菜单项的提问可能补上的参数：选一个、选几个、回车（全部）；是、否。
fn answers(m: &vnab_core::engine::MenuEntry) -> Vec<Vec<String>> {
    use vnab_core::engine::Ask;
    let mut out = vec![Vec::new()];
    for a in &m.asks {
        let extra: Vec<Vec<String>> = match a {
            Ask::Pick { multi, flag, .. } => {
                let one = |v: &str| flag.iter().cloned().chain([v.to_owned()]).collect::<Vec<_>>();
                let mut list = vec![one("a")];
                if *multi {
                    list.extend([Vec::new(), [one("a"), one("b")].concat()]);
                }
                list
            }
            Ask::YesNo { if_yes, if_no, .. } => vec![if_yes.clone(), if_no.clone()],
        };
        out = out.iter().flat_map(|o| extra.iter().map(|x| [o.clone(), x.clone()].concat())).collect();
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::{CommandFactory, Parser, Subcommand};

    #[derive(Parser)]
    #[command(about = "测试")]
    struct Cli {
        #[command(flatten)]
        common: Common,
        #[command(subcommand)]
        cmd: Option<Cmd>,
    }

    #[derive(Subcommand)]
    enum Cmd {
        /// 概览
        Info(InfoArgs),
        /// 封包
        #[command(subcommand)]
        Pak(Pak),
    }

    #[derive(Subcommand)]
    enum Pak {
        /// 列出
        List {
            /// 哪些
            arcs: Vec<String>,
            /// 几个
            #[arg(long, default_value = "3")]
            count: usize,
        },
    }

    const TOOL: Tool = Tool {
        id: "demo",
        parser: <Cli as CommandFactory>::command,
        english: &[("测试", "Test"), ("概览", "Overview"), ("封包", "ARCHIVE"), ("列出", "List"), ("哪些", "Which"), ("几个", "How many")],
        game: ("游戏目录", "Game directory"),
        encodings: ("编码", "Encodings"),
    };

    #[test]
    fn the_whole_command_line() {
        consistent(&TOOL, Vec::new).unwrap();
        assert!(check(&TOOL, Vec::new).is_err());
        let bad = Tool { english: &[], ..TOOL };
        assert!(consistent(&bad, Vec::new).is_err());
        i18n::with_zh(true, || {
            let a = |s: &str| s.split(' ').map(str::to_owned).collect::<Vec<_>>();
            let c: Cli = TOOL.open(&a("pak list x y -j 2 -g D:/g"), &Task::silent()).unwrap().unwrap();
            assert_eq!(
                (c.common.jobs, c.common.game.as_deref(), c.common.run(|| Ok(rayon::current_num_threads())).unwrap()),
                (Some(2), Some(Path::new("D:/g")), 2)
            );
            assert!(matches!(c.cmd, Some(Cmd::Pak(Pak::List { arcs, count: 3 })) if arcs == ["x", "y"]));
            for help in ["-h", "pak -h", "pak list -h", "-V"] {
                assert!(TOOL.open::<Cli>(&a(help), &Task::silent()).unwrap().is_none(), "{help}");
            }
            let e = TOOL.open::<Cli>(&a("nope"), &Task::silent()).err().unwrap().to_string();
            assert!(e.contains("未知命令：nope") && e.contains("vnab demo -h"), "{e}");
            assert!(TOOL.help().contains("--count <参数>  几个（默认 3）") || TOOL.help().contains("（默认 3）"));
        });
    }

    #[test]
    fn small_parts() {
        assert_eq!((size(5), size(1536), size(3 << 20), size(5 << 30)), ("5 B".into(), "1.5 KB".into(), "3.0 MB".into(), "5.0 GB".into()));
        assert!(read_encoding("auto").unwrap().is_none() && read_encoding("gbk").unwrap().is_some() && read_encoding("no-such").is_err());
    }

    #[test]
    fn info_report_aliases_help_and_validation() {
        use std::sync::{Arc, Mutex};
        use vnab_core::log::Record;
        use vnab_core::task::Sink;

        #[derive(Clone, Default)]
        struct Capture {
            records: Arc<Mutex<Vec<Record>>>,
            out: Arc<Mutex<String>>,
        }
        impl Sink for Capture {
            fn record(&self, r: &Record) {
                self.records.lock().unwrap().push(r.clone());
            }
            fn stdout(&self, text: &str) {
                self.out.lock().unwrap().push_str(text);
            }
        }

        let mut report = InfoReport {
            engine: "demo".into(),
            title: "Demo".into(),
            game_dir: PathBuf::from("G:/demo"),
            work_dir: PathBuf::from("G:/demo/workplace"),
            facts: vec![InfoFact::new("Key", "0x1234").note("exe")],
            archives: (0..12)
                .map(|i| InfoArchive {
                    path: format!("data{i}.pak"),
                    members: i + 1,
                    updated: usize::from(i == 0),
                    size: (i as u64 + 1) * 100,
                    encryption: "none".into(),
                    extra: BTreeMap::new(),
                })
                .collect(),
            warnings: Vec::new(),
            extra_columns: Vec::new(),
        };

        // 默认模式截断分组显示；`--all` 展开全部成员。
        let cap = Capture::default();
        report.emit(&InfoArgs::default(), &Task::new(cap.clone())).unwrap();
        let recs = cap.records.lock().unwrap().clone();
        let g = recs.iter().find_map(|r| if let Record::Group(g) = r { Some(g) } else { None }).unwrap();
        assert!(!g.open && g.shown > 0);
        assert!(cap.out.lock().unwrap().is_empty());

        let cap_all = Capture::default();
        report.emit(&InfoArgs { all: true, toml: false }, &Task::new(cap_all.clone())).unwrap();
        let recs_all = cap_all.records.lock().unwrap().clone();
        let g_all = recs_all.iter().find_map(|r| if let Record::Group(g) = r { Some(g) } else { None }).unwrap();
        assert!(g_all.open && g_all.shown == 0);

        // `--toml` 将全部 12 个封包的完整 TOML 写入 stdout，不产生日志记录。
        let cap_toml = Capture::default();
        report.emit(&InfoArgs { all: false, toml: true }, &Task::new(cap_toml.clone())).unwrap();
        assert!(cap_toml.records.lock().unwrap().is_empty());
        let parsed: InfoReport = toml::from_str(&cap_toml.out.lock().unwrap()).unwrap();
        assert_eq!(parsed.engine, "demo");
        assert_eq!(parsed.archives.len(), 12);
        assert_eq!(parsed.facts.len(), 1);
        report.archives.clear();

        // 别名禁令：子命令别名与参数别名均应被拒绝。
        #[derive(Parser)]
        #[command(about = "测试")]
        struct BadAliasCli {
            #[command(flatten)]
            common: Common,
            #[command(subcommand)]
            cmd: BadAliasCmd,
        }
        #[derive(Subcommand)]
        enum BadAliasCmd {
            /// 概览
            #[command(alias = "old-info")]
            Info(InfoArgs),
        }
        let bad_alias = Tool { parser: <BadAliasCli as CommandFactory>::command, ..TOOL };
        assert!(consistent(&bad_alias, Vec::new).is_err());

        // `help_for` 跳过带值选项的参数值（`-g info -h` 返回顶层帮助而非 `info` 帮助）。
        let a = |s: &str| s.split(' ').map(str::to_owned).collect::<Vec<_>>();
        let top = TOOL.help_for(&a("-g info -h")).unwrap();
        let sub = TOOL.help_for(&a("info -h")).unwrap();
        assert_ne!(top, sub);
        assert!(top.contains("pak list"));

        // `ValueValidation` 应保留底层解析错误细节。
        let err = TOOL.open::<Cli>(&a("pak list --count notnum"), &Task::silent()).err().unwrap().to_string();
        assert!(err.contains("notnum") && err.contains("digit"), "{err}");

        // 英文文案下 `undecodable_text` 应避免出现 `byte(s)`。
        let (one, two) =
            i18n::with_zh(false, || (undecodable_text(1, "cp932", Back::Restored, "--encoding"), undecodable_text(2, "cp932", Back::Restored, "--encoding")));
        assert!(one.contains("1 byte ") && !one.contains("(s)"), "{one}");
        assert!(two.contains("2 bytes ") && !two.contains("(s)"), "{two}");
    }
}
