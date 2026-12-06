//! 自动搜索路径（`Storages.addAutoPath`）：引擎按存储名找文件的规则，用来定虚拟路径里哪一份生效。
//!
//! 依据是吉里吉里 Z 的 `StorageIntf.cpp`：
//!
//! * `TVPAddAutoPath`：路径必须以 `>`（封包）、`/`、`\` 结尾，规范化后按调用的先后 `push_back` 进列表，重复的不加。
//! * `TVPRebuildAutoPathTable`：按列表的先后走一遍，目录列出里面的文件、封包（`xxx.xp3>` 或 `xxx.xp3>sub/`）列出前缀下的成员（不进子目录），
//!   以文件名（`TVPExtractStorageName`，不带目录）为键 `Add` 进表；同名的后加的替换先加的。
//! * `TVPGetPlacedPath(name)`：名字照写的样子先找（当前目录、绝对路径）；找不到才拿文件名去自动搜索路径的表里找。
//!
//! 所以游戏用文件名引用的资源（KAG 的 `storage=`），在后挂上的自动搜索路径里有同名文件时，用的是后挂上的那一份：
//! 补丁封包（启动脚本挂成 `xxx.xp3>` 的）根目录里的 `01_01.txt.scn` 替换掉先挂上的 `scn/` 目录（基础存储里的）里的同名文件。
//! 每个封包是独立的存储（`xxx.xp3>成员`），不在自动搜索路径的表里替换的成员不和别的存储合并（`crate::game::Game::vpath`）。
//!
//! 挂载的次序从游戏自己的启动脚本里求（`startup.tjs`，和它用 `Scripts.execStorage` / `KAGLoadScript` 执行的脚本，如
//! `system/Initialize.tjs`、`main/Storages.tjs`、`sysscn/append_init.tjs`）；编译过的 TJS2 字节码先反编译成源码（`tjs::decompile`）。
//! 这里是一个只求路径的静态求值：
//!
//! * 按语句的先后走：`var x = …` / `x = …` 记下变量的值，调用 `addAutoPath(…)` 记一处挂载，`execStorage("…")` / `KAGLoadScript("…")`
//!   支持直接路径与已挂上的自动路径目录（如 `Storages.tjs` → `main/storages.tjs`），调用脚本里定义的函数（预提升顶层函数定义，并支持别名链）
//!   时把实参代进形参、走它的函数体。
//! * 支持 KAGEX 常见挂载机制：`setupSubFolders` / `addArchiveWithSubFolder`、`Storages.dirlist` 与修订正则（如 `/^patch@r([1-9][0-9]*)\.xp3$/`）
//!   及 `currev.ini`（区分单最高修订与多修订递增，并记录被新修订覆盖而未挂载的旧修订封包），以及 `AppendDataConfig` 与 `patch_aftercall`
//!   （`patch_append<N>.xp3`、`_fix.xp3`、重命名与子目录追加封包）。
//! * 条件不求值，两边都走（多出来的挂载只在游戏里真有那个封包、目录时才算数）；`return`、匿名函数字面量、别的语句跳过。

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;
use std::sync::Arc;

use anyhow::{Context, Result, bail};

use crate::xp3::{self, Archive};

/// 自动搜索路径里的一项（按挂载的先后）。
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Mount {
    /// 目录（规范化，带结尾的 `/`，如 `scn/`）：相对当前目录，也就是基础存储（项目目录，`data.xp3>`）里的目录。
    Dir(String),
    /// 封包的根（`xxx.xp3>`）：`archives` 里的下标。
    Archive(usize),
    /// 封包内的子目录（`xxx.xp3>sub/`）：`archives` 里的下标与规范化子目录前缀（带结尾 `/`）。
    ArchiveDir(usize, String),
}

/// 启动脚本求值得到的自动搜索路径结果。
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct AutoPaths {
    pub mounts: Vec<Mount>,
    /// 单最高修订补丁模式下被新修订封包取代、未挂载的旧版修订封包：`(旧封包下标, 生效的新封包下标)`。
    pub superseded: Vec<(usize, usize)>,
}

/// 预筛已编译的 TJS2 字节码常量池：仅在包含自动搜索路径 / 脚本加载相关关键字时才反编译。
fn tjs2_may_mount(bytes: &[u8]) -> bool {
    const KEYWORDS: &[&str] = &[
        "addAutoPath",
        "addAutoSearchPath",
        "execStorage",
        "KAGLoadScript",
        "setupSubFolders",
        "addArchive",
        "useArchive",
        "AppendDataConfig",
        "patch_aftercall",
        "patch_append",
        "folder_append",
        "procxp3",
        "dirlist",
    ];
    let Ok(strings) = crate::tjs2::strings(bytes) else {
        return true;
    };
    strings.iter().any(|s| KEYWORDS.iter().any(|k| s.contains(k)) || s.to_ascii_lowercase().contains("xp3"))
}

/// 启动脚本里挂载的自动搜索路径，按先后。
pub fn read(
    archives: &[Arc<Archive>], map: &HashMap<String, (usize, usize)>, root: &Path, encoding: Option<vnab_core::encoding::Codepage>,
) -> Result<AutoPaths> {
    let loose_top: HashSet<String> = std::fs::read_dir(root).into_iter().flatten().flatten().map(|e| e.file_name().to_string_lossy().to_lowercase()).collect();
    let read_text = |name: &str| -> Result<String> {
        let n = xp3::normal(name);
        let bytes = if let Some(&(a, i)) = map.get(&n) {
            let arc = archives.get(a).context(tr!("封包索引越界", "archive index out of range"))?;
            anyhow::ensure!(
                arc.scheme.is_some(),
                "{}",
                trf!("{} 的过滤器未识别，无法读取 {name}", "the filter of {} is unidentified; cannot read {name}", arc.name())
            );
            arc.read(i).with_context(|| name.to_owned())?
        } else {
            let first = n.split('/').next().unwrap_or_default();
            if !first.is_empty() && loose_top.contains(first) {
                let loose = root.join(name);
                if loose.is_file() {
                    crate::fsx::read(&loose).with_context(|| name.to_owned())?
                } else {
                    bail!("{}", trf!("游戏里没有 {name}", "the game has no {name}"))
                }
            } else {
                bail!("{}", trf!("游戏里没有 {name}", "the game has no {name}"))
            }
        };
        match crate::ops::detect_member(name, &bytes) {
            crate::ops::Kind::Text => Ok(crate::text::decode(&bytes, encoding).with_context(|| name.to_owned())?.text),
            // 编译过的 TJS2 字节码：先用常量池关键字预筛，无关脚本跳过反编译以加速打开。
            crate::ops::Kind::Tjs2 => {
                if !tjs2_may_mount(&bytes) {
                    return Ok(String::new());
                }
                crate::tjs::decompile::source(&bytes).with_context(|| trf!("反编译 {name}", "decompiling {name}"))
            }
            _ => bail!("{}", trf!("{name} 不是 TJS 脚本", "{name} is not a TJS script")),
        }
    };
    let names: Vec<String> =
        archives.iter().map(|a| a.path.strip_prefix(root).unwrap_or(&a.path).to_string_lossy().replace('\\', "/").to_lowercase()).collect();
    eval_scripts(&read_text, &names)
}

fn eval_scripts(read_text: &dyn Fn(&str) -> Result<String>, names: &[String]) -> Result<AutoPaths> {
    let mut run = Run {
        read: read_text,
        archive_names: names,
        funcs: HashMap::new(),
        aliases: HashMap::new(),
        seen: HashSet::new(),
        missing: HashSet::new(),
        calling: HashSet::new(),
        called: HashSet::new(),
        user_calls: 0,
        out: Vec::new(),
        append_cfg: AppendConfig::default(),
        has_aftercall: false,
        pending_append: false,
        saw_append_script: false,
        emitted_append: false,
    };
    run.file("startup.tjs", 0)?;
    if run.pending_append || (run.saw_append_script && !run.emitted_append) {
        run.pending_append = false;
        run.emit_append_patches();
    }
    let mut mounts: Vec<Mount> = Vec::new();
    let mut superseded: Vec<(usize, usize)> = Vec::new();
    for item in run.out {
        match item {
            OutItem::Path(p) => {
                for m in resolve(&p, names) {
                    if !mounts.contains(&m) {
                        mounts.push(m);
                    }
                }
            }
            OutItem::RevPatch { prefix, suffix, currev, multi } => {
                let (add, sup) = resolve_rev_patch(&prefix, &suffix, currev, multi, names);
                for m in add {
                    if !mounts.contains(&m) {
                        mounts.push(m);
                    }
                }
                for pair in sup {
                    if !superseded.contains(&pair) {
                        superseded.push(pair);
                    }
                }
            }
        }
    }
    Ok(AutoPaths { mounts, superseded })
}

// ---------------------------------------------------------------- 词法

#[derive(Debug, Clone, PartialEq)]
enum Tok {
    Ident(String),
    Str(String),
    Int(i64),
    Num,
    Regex(String),
    P(char),
    /// `==`、`!=`、`<=`、`>=`、`===`、`!==`（和赋值的 `=` 分开）。
    Cmp,
}

fn regex_can_start(prev: Option<&Tok>) -> bool {
    match prev {
        None | Some(Tok::Cmp) => true,
        Some(Tok::P(c)) => !matches!(c, ')' | ']'),
        Some(Tok::Ident(s)) => matches!(s.as_str(), "return" | "typeof" | "delete" | "in" | "instanceof" | "new" | "else" | "throw" | "case" | "void"),
        Some(Tok::Str(_) | Tok::Int(_) | Tok::Num | Tok::Regex(_)) => false,
    }
}

fn lex(src: &str) -> Vec<Tok> {
    let c: Vec<char> = src.chars().collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i < c.len() {
        let ch = c[i];
        if ch.is_whitespace() {
            i += 1;
        } else if ch == '/' && c.get(i + 1) == Some(&'/') {
            while i < c.len() && c[i] != '\n' {
                i += 1;
            }
        } else if ch == '/' && c.get(i + 1) == Some(&'*') {
            i += 2;
            while i + 1 < c.len() && !(c[i] == '*' && c[i + 1] == '/') {
                i += 1;
            }
            i += 2;
        } else if ch == '/' && regex_can_start(out.last()) {
            // 正则字面量 `/pattern/flags`：保留 pattern 供修订补丁解析，并避免里面的 `//`、`"`、`'` 破坏词法切分。
            let mut j = i + 1;
            let mut in_class = false;
            let mut pat_end = None;
            while j < c.len() && c[j] != '\n' && c[j] != '\r' {
                if c[j] == '\\' && j + 1 < c.len() {
                    j += 2;
                    continue;
                }
                if c[j] == '[' {
                    in_class = true;
                } else if c[j] == ']' {
                    in_class = false;
                } else if c[j] == '/' && !in_class {
                    pat_end = Some(j);
                    j += 1;
                    while j < c.len() && c[j].is_ascii_alphabetic() {
                        j += 1;
                    }
                    break;
                }
                j += 1;
            }
            if let Some(end) = pat_end {
                let pat: String = c[i + 1..end].iter().collect();
                out.push(Tok::Regex(pat));
                i = j;
            } else {
                out.push(Tok::P('/'));
                i += 1;
            }
        } else if ch == '"' || ch == '\'' {
            let mut s = String::new();
            i += 1;
            while i < c.len() && c[i] != ch {
                if c[i] == '\\' && i + 1 < c.len() {
                    i += 1;
                    s.push(match c[i] {
                        'n' => '\n',
                        't' => '\t',
                        o => o,
                    });
                } else {
                    s.push(c[i]);
                }
                i += 1;
            }
            i += 1;
            out.push(Tok::Str(s));
        } else if ch.is_ascii_digit() {
            let start = i;
            while i < c.len() && (c[i].is_ascii_alphanumeric() || c[i] == '.') {
                i += 1;
            }
            let raw: String = c[start..i].iter().collect();
            if raw.chars().all(|d| d.is_ascii_digit())
                && let Ok(v) = raw.parse::<i64>()
            {
                out.push(Tok::Int(v));
            } else {
                out.push(Tok::Num);
            }
        } else if ch.is_alphabetic() || ch == '_' {
            let start = i;
            while i < c.len() && (c[i].is_alphanumeric() || c[i] == '_') {
                i += 1;
            }
            out.push(Tok::Ident(c[start..i].iter().collect()));
        } else if matches!(ch, '=' | '!' | '<' | '>') && c.get(i + 1) == Some(&'=') {
            i += 2;
            if c.get(i) == Some(&'=') {
                i += 1;
            }
            out.push(Tok::Cmp);
        } else {
            out.push(Tok::P(ch));
            i += 1;
        }
    }
    out
}

/// 从 `open`（一个开括号）到配对的闭括号的位置。
fn close(t: &[Tok], open: usize) -> usize {
    let (o, cl) = match t.get(open) {
        Some(Tok::P('(')) => ('(', ')'),
        Some(Tok::P('[')) => ('[', ']'),
        Some(Tok::P('{')) => ('{', '}'),
        _ => return open,
    };
    let mut depth = 0;
    for (k, x) in t.iter().enumerate().skip(open) {
        if *x == Tok::P(o) {
            depth += 1;
        } else if *x == Tok::P(cl) {
            depth -= 1;
            if depth == 0 {
                return k;
            }
        }
    }
    t.len()
}

/// 按顶层的 `sep` 拆开。
fn split_top(t: &[Tok], sep: char) -> Vec<&[Tok]> {
    let mut out = Vec::new();
    let (mut depth, mut start) = (0i32, 0);
    for (k, x) in t.iter().enumerate() {
        match x {
            Tok::P('(' | '[' | '{') => depth += 1,
            Tok::P(')' | ']' | '}') => depth -= 1,
            Tok::P(c) if *c == sep && depth == 0 => {
                out.push(&t[start..k]);
                start = k + 1;
            }
            _ => {}
        }
    }
    out.push(&t[start..]);
    out
}

// ---------------------------------------------------------------- 求值

/// 变量的值：可能的字符串（`\0` 是无法求值的一段）。
type Val = Vec<String>;

const UNKNOWN: &str = "\0";
/// 一个值最多记这么多种可能（数组常量、相加的组合）。
const VALS_MAX: usize = 256;

struct Func {
    params: Vec<String>,
    body: Vec<Tok>,
}

enum OutItem {
    Path(String),
    RevPatch { prefix: String, suffix: String, currev: i64, multi: bool },
}

#[derive(Debug, Clone)]
enum AppendEntry {
    Disabled,
    One(String),
    Many(Vec<String>),
}

#[derive(Debug, Default)]
struct AppendConfig {
    min: Option<i64>,
    max: Option<i64>,
    /// `"patch_appendN"` -> 映射值（重命名字符串、多封包数组、或 `null` 禁用）。
    entries: HashMap<String, AppendEntry>,
    /// `"folder_appendN"` -> 候选子目录列表。
    folders: HashMap<String, Vec<String>>,
}

/// 静态求值时允许展开的用户函数总调用次数上限，防止多分支方法名碰撞产生组合爆炸。
const MAX_USER_CALLS: usize = 2048;

struct Run<'a> {
    read: &'a dyn Fn(&str) -> Result<String>,
    archive_names: &'a [String],
    funcs: HashMap<String, Arc<Func>>,
    aliases: HashMap<String, String>,
    seen: HashSet<String>,
    missing: HashSet<String>,
    calling: HashSet<String>,
    called: HashSet<(String, Vec<String>, bool)>,
    user_calls: usize,
    /// 挂载的路径与修订补丁指令，按先后。
    out: Vec<OutItem>,
    append_cfg: AppendConfig,
    has_aftercall: bool,
    pending_append: bool,
    saw_append_script: bool,
    emitted_append: bool,
}

impl Run<'_> {
    /// 读取脚本或配置文件：先按原路径找，找不到时按已挂载的自动路径目录从后往前找（同 `TVPGetPlacedPath`）。
    fn read_any(&self, name: &str) -> Result<(String, String)> {
        let direct = xp3::normal(name);
        if self.seen.contains(&direct) {
            return Ok((direct, String::new()));
        }
        if !self.missing.contains(&direct)
            && let Ok(s) = (self.read)(name)
        {
            return Ok((direct, s));
        }
        if !name.contains(['/', '\\']) {
            for item in self.out.iter().rev() {
                let OutItem::Path(p) = item else { continue };
                let d = p.replace('\\', "/").to_lowercase();
                let d = d.trim_start_matches("./");
                if !d.ends_with('/') || d.contains('>') || d.contains('\0') || d.contains(':') {
                    continue;
                }
                let cand = format!("{d}{name}");
                let norm = xp3::normal(&cand);
                if self.seen.contains(&norm) {
                    return Ok((norm, String::new()));
                }
                if !self.missing.contains(&norm)
                    && let Ok(s) = (self.read)(&cand)
                {
                    return Ok((norm, s));
                }
            }
        }
        bail!("{}", trf!("游戏里没有 {name}", "the game has no {name}"))
    }

    fn file(&mut self, name: &str, depth: usize) -> Result<()> {
        if depth > 8 {
            return Ok(());
        }
        let norm_in = xp3::normal(name);
        if self.seen.contains(&norm_in) {
            return Ok(());
        }
        let (key, src) = match self.read_any(name) {
            Ok(v) => v,
            Err(e) => {
                if name.contains(['/', '\\']) {
                    self.missing.insert(norm_in);
                }
                return Err(e);
            }
        };
        if !self.seen.insert(key) {
            return Ok(());
        }
        let toks = lex(&src);
        // 反编译后的 TJS2 字节码里局部变量 `procxp3` 会变成寄存器名 `v0`，因此同时按 `AppendDataConfig` + `patch_append` + `addAutoPath` 识别。
        let is_append_script = (src.contains("patch_append") && src.contains("procxp3"))
            || (src.contains("AppendDataConfig") && src.contains("patch_append") && src.contains("addAutoPath"));
        if is_append_script {
            self.saw_append_script = true;
        }
        let mut env = HashMap::new();
        self.hoist_funcs(&toks);
        self.block(&toks, &mut env, depth, is_append_script);
        // 没有全局 `patch_aftercall` 列表时，append_init 直接立即执行挂载。
        if is_append_script && !self.has_aftercall && !self.pending_append && !self.emitted_append {
            self.emit_append_patches();
        }
        Ok(())
    }

    /// 预提升顶层具名函数定义，允许函数在定义前被调用。
    fn hoist_funcs(&mut self, t: &[Tok]) {
        let mut i = 0;
        let mut brace_depth = 0usize;
        while i < t.len() {
            match &t[i] {
                Tok::P('{') => {
                    brace_depth += 1;
                    i += 1;
                }
                Tok::P('}') => {
                    brace_depth = brace_depth.saturating_sub(1);
                    i += 1;
                }
                Tok::Ident(k) if k == "function" && brace_depth == 0 => {
                    if let Some((Some(name), func, next)) = parse_func_def(t, i) {
                        self.funcs.insert(name, Arc::new(func));
                        i = next;
                    } else {
                        i += 1;
                    }
                }
                _ => i += 1,
            }
        }
    }

    /// 走一段语句。
    fn block(&mut self, t: &[Tok], env: &mut HashMap<String, Val>, depth: usize, in_append_script: bool) {
        let mut i = 0;
        while i < t.len() {
            match &t[i] {
                // 函数定义：记下来，调用时才走。匿名函数（`function(…) {…}`）跳过。
                Tok::Ident(k) if k == "function" => {
                    if let Some((name, func, next)) = parse_func_def(t, i) {
                        if let Some(n) = name {
                            self.funcs.insert(n, Arc::new(func));
                        }
                        i = next;
                    } else {
                        i += 1;
                    }
                }
                // `try { ... } [catch ... { ... }]`：检测修订补丁扫描块（`Storages.dirlist` + 修订正则 + `currev.ini`）。
                Tok::Ident(k) if k == "try" && t.get(i + 1) == Some(&Tok::P('{')) => {
                    let ob = i + 1;
                    let cb = close(t, ob);
                    let body = &t[ob + 1..cb.min(t.len())];
                    if let Some(rev) = self.try_eval_rev_patch(body) {
                        self.out.push(rev);
                        i = skip_catch(t, cb + 1);
                    } else {
                        self.block(body, env, depth, in_append_script);
                        i = cb + 1;
                    }
                }
                // `with(AppendDataConfig) { ... }`：提取 `.min` / `.max` 默认配置。
                Tok::Ident(k)
                    if k == "with"
                        && t.get(i + 1) == Some(&Tok::P('('))
                        && matches!(t.get(i + 2), Some(Tok::Ident(n)) if n == "AppendDataConfig")
                        && t.get(i + 3) == Some(&Tok::P(')'))
                        && t.get(i + 4) == Some(&Tok::P('{')) =>
                {
                    let ob = i + 4;
                    let cb = close(t, ob);
                    parse_append_with_block(&t[ob + 1..cb.min(t.len())], &mut self.append_cfg);
                    i = cb + 1;
                }
                // `patch_aftercall.add(...)` 或 `patch_aftercall.count`：登记或触发延迟的追加补丁挂载。
                Tok::Ident(n) if n == "patch_aftercall" && t.get(i + 1) == Some(&Tok::P('.')) => match t.get(i + 2) {
                    Some(Tok::Ident(m)) if m == "add" && t.get(i + 3) == Some(&Tok::P('(')) => {
                        let pc = close(t, i + 3);
                        if in_append_script {
                            self.pending_append = true;
                        }
                        i = pc + 1;
                    }
                    Some(Tok::Ident(m)) if m == "count" => {
                        if self.pending_append {
                            self.pending_append = false;
                            self.emit_append_patches();
                        }
                        i += 3;
                    }
                    _ => i += 1,
                },
                // `global.AppendDataConfig = %[ ... ]` / `AppendDataConfig = %[ ... ]`
                Tok::Ident(n) if n == "AppendDataConfig" && t.get(i + 1) == Some(&Tok::P('=')) => {
                    let end = stmt_end(t, i + 2);
                    parse_append_dict_rhs(&t[i + 2..end], &mut self.append_cfg);
                    i = end;
                }
                Tok::Ident(n) if n == "AppendDataConfig" && t.get(i + 1) == Some(&Tok::P('[')) => {
                    let bc = close(t, i + 1);
                    if t.get(bc + 1) == Some(&Tok::P('=')) {
                        let end = stmt_end(t, bc + 2);
                        if let [Tok::Str(k)] = &t[i + 2..bc.min(t.len())] {
                            parse_append_entry_assign(k, &t[bc + 2..end], &mut self.append_cfg);
                        }
                        i = end;
                    } else {
                        i += 1;
                    }
                }
                Tok::Ident(n) if n == "AppendDataConfig" && t.get(i + 1) == Some(&Tok::P('.')) => {
                    if let (Some(Tok::Ident(field)), Some(Tok::P('='))) = (t.get(i + 2), t.get(i + 3)) {
                        let end = stmt_end(t, i + 4);
                        parse_append_field_assign(field, &t[i + 4..end], &mut self.append_cfg, false);
                        i = end;
                    } else {
                        i += 1;
                    }
                }
                // 赋值：`var x = …`、`x = …`（不是 `==`）。
                Tok::Ident(k) if k == "var" => i += 1,
                Tok::Ident(n) if t.get(i + 1) == Some(&Tok::P('=')) => {
                    let end = stmt_end(t, i + 2);
                    let rhs = &t[i + 2..end];
                    if n == "patch_aftercall" && matches!(rhs, [Tok::P('['), Tok::P(']')]) {
                        self.has_aftercall = true;
                    } else if let [Tok::Ident(f)] = rhs
                        && (self.funcs.contains_key(f) || self.aliases.contains_key(f))
                    {
                        self.aliases.insert(n.clone(), f.clone());
                    } else if let Some(Tok::P('[')) = rhs.first()
                        && close(rhs, 0) + 1 == rhs.len()
                    {
                        let items = split_top(&rhs[1..rhs.len() - 1], ',');
                        env.insert(n.clone(), items.into_iter().filter_map(|x| if let [Tok::Str(s)] = x { Some(s.clone()) } else { None }).collect());
                    } else {
                        // 右边里的调用也要走（`x = useArchiveIfExists(…)`），但跳过匿名函数体。
                        self.calls_in(rhs, env, depth, in_append_script);
                        let v = self.eval(rhs, env);
                        env.insert(n.clone(), v);
                    }
                    i = end;
                }
                Tok::Ident(_) if t.get(i + 1) == Some(&Tok::P('(')) => {
                    let pc = close(t, i + 1);
                    self.call(&t[i..=pc.min(t.len() - 1)], env, depth, in_append_script);
                    i = pc + 1;
                }
                _ => i += 1,
            }
        }
    }

    /// 表达式里的调用（赋值的右边）；跳过匿名函数体，避免未调用的闭包被误执行。
    fn calls_in(&mut self, t: &[Tok], env: &mut HashMap<String, Val>, depth: usize, in_append_script: bool) {
        let mut i = 0;
        while i < t.len() {
            if matches!(&t[i], Tok::Ident(k) if k == "function")
                && let Some((_, _, next)) = parse_func_def(t, i)
            {
                i = next;
                continue;
            }
            if let Tok::Ident(n) = &t[i]
                && n == "patch_aftercall"
                && t.get(i + 1) == Some(&Tok::P('.'))
                && matches!(t.get(i + 2), Some(Tok::Ident(m)) if m == "count")
            {
                if self.pending_append {
                    self.pending_append = false;
                    self.emit_append_patches();
                }
                i += 3;
                continue;
            }
            if let Tok::Ident(_) = &t[i]
                && t.get(i + 1) == Some(&Tok::P('('))
            {
                let pc = close(t, i + 1);
                self.call(&t[i..=pc.min(t.len() - 1)], env, depth, in_append_script);
                i = pc + 1;
            } else {
                i += 1;
            }
        }
    }

    /// 尝试解析修订补丁扫描块：`Storages.dirlist(...)` + `/^prefix([1-9][0-9]*)suffix$/` + `currev.ini` + `addAutoPath(...)`。
    fn try_eval_rev_patch(&self, body: &[Tok]) -> Option<OutItem> {
        let has_dirlist = body.iter().any(|x| matches!(x, Tok::Ident(n) if n == "dirlist"));
        let has_add = body.iter().any(|x| matches!(x, Tok::Ident(n) if n == "addAutoPath"));
        if !has_dirlist || !has_add {
            return None;
        }
        let (prefix, suffix) = body.iter().find_map(|x| match x {
            Tok::Regex(pat) => parse_rev_regex(pat),
            _ => None,
        })?;
        // 收集局部整数和字符串变量。
        let mut ints: HashMap<String, i64> = HashMap::new();
        let mut strs: HashMap<String, String> = HashMap::new();
        let mut i = 0;
        while i < body.len() {
            if let (Some(Tok::Ident(n)), Some(Tok::P('='))) = (body.get(i), body.get(i + 1)) {
                match body.get(i + 2) {
                    Some(Tok::Int(v)) => {
                        ints.entry(n.clone()).or_insert(*v);
                    }
                    Some(Tok::P('-')) if matches!(body.get(i + 3), Some(Tok::Int(_))) => {
                        if let Some(Tok::Int(v)) = body.get(i + 3) {
                            ints.entry(n.clone()).or_insert(-*v);
                        }
                    }
                    Some(Tok::Str(s)) => {
                        strs.entry(n.clone()).or_insert_with(|| s.clone());
                    }
                    _ => {}
                }
            }
            i += 1;
        }
        // 判断多修订开关：寻找 `if(flag) { ... .add(...) }` 中的 flag 变量（如 `var v0 = 0` → 仅挂最高修订）。
        let mut multi = true;
        for k in 0..body.len() {
            if matches!(body.get(k), Some(Tok::Ident(w)) if w == "if")
                && body.get(k + 1) == Some(&Tok::P('('))
                && let Some(Tok::Ident(flag)) = body.get(k + 2)
                && body.get(k + 3) == Some(&Tok::P(')'))
                && body.get(k + 4) == Some(&Tok::P('{'))
            {
                let cb = close(body, k + 4);
                let branch = &body[k + 5..cb.min(body.len())];
                if branch.iter().any(|x| matches!(x, Tok::Ident(m) if m == "add"))
                    && let Some(&v) = ints.get(flag)
                {
                    multi = v != 0;
                    break;
                }
            }
        }
        // 读取当前版本号（如 `Scripts.evalStorage(v7)` → `"currev.ini"`）。
        let mut currev = -1i64;
        for k in 0..body.len() {
            if matches!(body.get(k), Some(Tok::Ident(w)) if w == "evalStorage") && body.get(k + 1) == Some(&Tok::P('(')) {
                let pc = close(body, k + 1);
                let arg = &body[k + 2..pc.min(body.len())];
                let ini = match arg {
                    [Tok::Str(s)] => Some(s.as_str()),
                    [Tok::Ident(v)] => strs.get(v).map(String::as_str),
                    _ => None,
                };
                if let Some(name) = ini
                    && let Ok((_, txt)) = self.read_any(name)
                    && let Some(v) = parse_currev(&txt)
                {
                    currev = v;
                }
                break;
            }
        }
        Some(OutItem::RevPatch { prefix, suffix, currev, multi })
    }

    /// 展开 `AppendDataConfig` + `append_init.tjs` 的追加补丁封包（`patch_append<N>.xp3` / 重命名封包及其 `patch_<name>.xp3` 与 `<name>_fix.xp3`）。
    fn emit_append_patches(&mut self) {
        self.emitted_append = true;
        let min = self.append_cfg.min.unwrap_or(0).clamp(0, 999);
        let max = self.append_cfg.max.unwrap_or(99).clamp(min, 999);
        let has_archive = |rel: &str| -> bool {
            let want = rel.replace('\\', "/").to_lowercase();
            let want = want.trim_start_matches("./");
            self.archive_names.iter().any(|n| {
                let shown = if want.contains('/') { n.as_str() } else { n.rsplit('/').next().unwrap_or(n) };
                shown == want
            })
        };
        let mount_one = |name: &str, folders: &[String], out: &mut Vec<OutItem>| -> bool {
            if name.is_empty() {
                return false;
            }
            for f in folders {
                let f = f.trim_matches(['/', '\\']);
                if f.is_empty() {
                    continue;
                }
                let p = format!("{f}/{name}.xp3");
                if has_archive(&p) {
                    out.push(OutItem::Path(format!("{p}>")));
                    return true;
                }
            }
            let p = format!("{name}.xp3");
            if has_archive(&p) {
                out.push(OutItem::Path(format!("{p}>")));
                return true;
            }
            false
        };
        // `append_init.tjs` 对每个挂载成功的追加包 `<name>` 还会自动挂接同名的 `<name>_fix.xp3` 与 `patch_<name>.xp3`（如 `patch_locale_cn.xp3`、`patch_uncensored1.xp3`）。
        let mount_with_fixes = |name: &str, folders: &[String], out: &mut Vec<OutItem>| -> bool {
            if !mount_one(name, folders, out) {
                return false;
            }
            let fix = format!("{name}_fix");
            mount_one(&fix, folders, out);
            if !name.to_ascii_lowercase().starts_with("patch_") {
                let patch = format!("patch_{name}");
                if mount_one(&patch, folders, out) {
                    let patch_fix = format!("{patch}_fix");
                    mount_one(&patch_fix, folders, out);
                }
            }
            true
        };
        for n in min..=max {
            let key = format!("patch_append{n}");
            let folder_key = format!("folder_append{n}");
            let folders = self.append_cfg.folders.get(&folder_key).cloned().unwrap_or_default();
            match self.append_cfg.entries.get(&key).cloned() {
                Some(AppendEntry::Disabled) => {}
                Some(AppendEntry::One(name)) => {
                    mount_with_fixes(&name, &folders, &mut self.out);
                }
                Some(AppendEntry::Many(list)) => {
                    if let Some((first, rest)) = list.split_first()
                        && mount_with_fixes(first, &folders, &mut self.out)
                    {
                        for item in rest {
                            mount_with_fixes(item, &folders, &mut self.out);
                        }
                    }
                }
                None => {
                    mount_with_fixes(&key, &folders, &mut self.out);
                }
            }
        }
    }

    /// 一处调用：`名字 ( 实参 )`。
    fn call(&mut self, t: &[Tok], env: &mut HashMap<String, Val>, depth: usize, in_append_script: bool) {
        let Some(Tok::Ident(name)) = t.first() else { return };
        let args: Vec<&[Tok]> = if t.len() > 3 { split_top(&t[2..t.len() - 1], ',') } else { Vec::new() };
        match name.as_str() {
            "addAutoPath" => {
                if let Some(a) = args.first() {
                    let v = self.eval(a, env);
                    self.out.extend(v.into_iter().map(OutItem::Path));
                }
            }
            "execStorage" | "KAGLoadScript" | "KAGLoadScriptOnce" | "KAGLoadScriptIfExists" => {
                if let Some(a) = args.first() {
                    for s in self.eval(a, env) {
                        if !s.is_empty() && !s.contains('\0') {
                            // 读不了的被执行脚本不算错：它不一定是挂载路径的那个。
                            let _ = self.file(&s, depth + 1);
                        }
                    }
                }
            }
            "setupSubFolders" => {
                if let Some(a) = args.first() {
                    let paths = eval_string_list(a, env);
                    let mut grouped: Vec<(String, Vec<String>)> = Vec::new();
                    for raw in paths {
                        let norm = raw.replace('\\', "/");
                        let norm = norm.trim_matches('/');
                        let Some((top, rest)) = norm.split_once('/') else { continue };
                        if top.is_empty() || rest.is_empty() {
                            continue;
                        }
                        if let Some((_, subs)) = grouped.iter_mut().find(|(k, _)| k.eq_ignore_ascii_case(top)) {
                            subs.push(rest.to_owned());
                        } else {
                            grouped.push((top.to_owned(), vec![rest.to_owned()]));
                        }
                    }
                    for (top, subs) in grouped {
                        self.mount_archive_with_subs(&top, &subs);
                    }
                }
            }
            "addArchiveWithSubFolder" => {
                if let Some((first, rest)) = args.split_first() {
                    let tops = self.eval(first, env);
                    let mut subs = Vec::new();
                    for r in rest {
                        subs.extend(eval_string_list(r, env));
                    }
                    for top in tops {
                        if !top.is_empty() && !top.contains('\0') {
                            self.mount_archive_with_subs(&top, &subs);
                        }
                    }
                }
            }
            _ => {
                // 沿多跳别名链解析目标函数，带已访问集防循环别名死循环。
                let mut target = name.clone();
                let mut hops = HashSet::new();
                while let Some(next) = self.aliases.get(&target) {
                    if !hops.insert(target.clone()) {
                        break;
                    }
                    target = next.clone();
                }
                if depth > 12 || self.user_calls >= MAX_USER_CALLS || !self.funcs.contains_key(&target) || self.calling.contains(&target) {
                    // 别的调用（`if`、`while`、`with` 也是这样读进来的）：实参里的赋值、调用照样走（`if(x = a + b)`）。
                    for a in &args {
                        self.block(a, env, depth, in_append_script);
                    }
                    return;
                }
                let vals: Vec<Val> = args.iter().map(|a| self.eval(a, env)).collect();
                let Some(func) = self.funcs.get(&target).cloned() else {
                    return;
                };
                self.calling.insert(target.clone());
                // 实参有几种可能（数组常量里的每一个）就走几遍；同一 (函数, 实参, 上下文) 记忆化跳过重复展开。
                let n = vals.iter().map(Vec::len).max().unwrap_or(1).max(1);
                for k in 0..n {
                    if self.user_calls >= MAX_USER_CALLS {
                        break;
                    }
                    let mut arg_key = Vec::with_capacity(func.params.len());
                    let mut local: HashMap<String, Val> = HashMap::with_capacity(func.params.len());
                    for (p, v) in func.params.iter().zip(&vals) {
                        let one = v.get(k).or_else(|| v.first()).cloned().unwrap_or_else(|| UNKNOWN.to_owned());
                        arg_key.push(one.clone());
                        local.insert(p.clone(), vec![one]);
                    }
                    if !self.called.insert((target.clone(), arg_key, in_append_script)) {
                        continue;
                    }
                    self.user_calls += 1;
                    self.block(&func.body, &mut local, depth + 1, in_append_script);
                }
                self.calling.remove(&target);
            }
        }
    }

    fn mount_archive_with_subs(&mut self, top: &str, subs: &[String]) {
        let top = top.trim_matches(['/', '\\']);
        if top.is_empty() {
            return;
        }
        self.out.push(OutItem::Path(format!("{top}/")));
        self.out.push(OutItem::Path(format!("{top}.xp3>")));
        for sub in subs {
            let sub = sub.trim_matches(['/', '\\']);
            if sub.is_empty() {
                continue;
            }
            self.out.push(OutItem::Path(format!("{top}/{sub}/")));
            self.out.push(OutItem::Path(format!("{top}.xp3>{sub}/")));
        }
    }

    /// 字符串相加的值。
    fn eval(&self, t: &[Tok], env: &HashMap<String, Val>) -> Val {
        let mut acc: Val = vec![String::new()];
        for term in split_top(t, '+') {
            let v = self.term(term, env);
            let mut next = Vec::new();
            for a in &acc {
                for b in &v {
                    if next.len() < VALS_MAX {
                        next.push(format!("{a}{b}"));
                    }
                }
            }
            acc = next;
        }
        let mut seen = HashSet::with_capacity(acc.len());
        acc.retain(|s| seen.insert(s.clone()));
        acc
    }

    fn term(&self, t: &[Tok], env: &HashMap<String, Val>) -> Val {
        let unknown = || vec![UNKNOWN.to_owned()];
        match t {
            [Tok::Str(s)] => vec![s.clone()],
            [Tok::P('('), .., Tok::P(')')] if close(t, 0) + 1 == t.len() => self.eval(&t[1..t.len() - 1], env),
            _ => {
                // `a.b.c`、`.f(x)`、`x[i]`：看最后一段。
                let last_ident = t.iter().rev().find_map(|x| if let Tok::Ident(n) = x { Some(n.as_str()) } else { None });
                if let Some(open) = t.iter().position(|x| *x == Tok::P('('))
                    && close(t, open) + 1 == t.len()
                {
                    let fname = t[..open].iter().rev().find_map(|x| if let Tok::Ident(n) = x { Some(n.as_str()) } else { None });
                    let inner = self.eval(&t[open + 1..t.len() - 1], env);
                    return match fname {
                        Some("chopStorageExt") => inner.into_iter().map(|s| chop_ext(&s)).collect(),
                        Some("extractStorageName") => inner.into_iter().map(|s| leaf(&s)).collect(),
                        Some("toLowerCase") => inner.into_iter().map(|s| s.to_lowercase()).collect(),
                        _ => unknown(),
                    };
                }
                if let [Tok::Ident(n), Tok::P('['), .., Tok::P(']')] = t {
                    return env.get(n).cloned().filter(|v| !v.is_empty()).unwrap_or_else(unknown);
                }
                match (t, last_ident) {
                    ([Tok::Ident(n)], _) if env.contains_key(n) => env[n].clone(),
                    (_, Some(n)) if n.ends_with("Path") => vec![String::new()],
                    _ => unknown(),
                }
            }
        }
    }
}

fn parse_func_def(t: &[Tok], from: usize) -> Option<(Option<String>, Func, usize)> {
    let name = match t.get(from + 1) {
        Some(Tok::Ident(n)) => Some(n.clone()),
        _ => None,
    };
    let open = t.iter().skip(from).position(|x| *x == Tok::P('(')).map(|p| p + from)?;
    let pc = close(t, open);
    let params: Vec<String> = split_top(&t[open + 1..pc.min(t.len())], ',')
        .into_iter()
        .filter_map(|p| match p.first() {
            Some(Tok::Ident(n)) => Some(n.clone()),
            _ => None,
        })
        .collect();
    let ob = t.iter().skip(pc).position(|x| *x == Tok::P('{')).map(|p| p + pc)?;
    let cb = close(t, ob);
    Some((name, Func { params, body: t[ob + 1..cb.min(t.len())].to_vec() }, cb + 1))
}

fn skip_catch(t: &[Tok], mut at: usize) -> usize {
    if matches!(t.get(at), Some(Tok::Ident(k)) if k == "catch") {
        at += 1;
        if t.get(at) == Some(&Tok::P('(')) {
            at = close(t, at) + 1;
        }
        if t.get(at) == Some(&Tok::P('{')) {
            at = close(t, at) + 1;
        }
    }
    at
}

fn eval_string_list(t: &[Tok], env: &HashMap<String, Val>) -> Vec<String> {
    if let Some(Tok::P('[')) = t.first()
        && close(t, 0) + 1 == t.len()
    {
        return split_top(&t[1..t.len() - 1], ',').into_iter().filter_map(|x| if let [Tok::Str(s)] = x { Some(s.clone()) } else { None }).collect();
    }
    match t {
        [Tok::Str(s)] => vec![s.clone()],
        [Tok::Ident(n)] => env.get(n).cloned().unwrap_or_default(),
        _ => Vec::new(),
    }
}

fn parse_append_dict_rhs(rhs: &[Tok], cfg: &mut AppendConfig) {
    let Some(pct) = rhs.iter().position(|x| *x == Tok::P('%')) else { return };
    if rhs.get(pct + 1) != Some(&Tok::P('[')) {
        return;
    }
    let end = close(rhs, pct + 1);
    let body = &rhs[pct + 2..end.min(rhs.len())];
    for item in split_top(body, ',') {
        if item.is_empty() {
            continue;
        }
        // 支持 `"k" => val` / `k => val` / `k: val`
        let (key, val) = if let Some(arrow) = (0..item.len().saturating_sub(1)).find(|&k| item[k] == Tok::P('=') && item[k + 1] == Tok::P('>')) {
            let k = match &item[..arrow] {
                [Tok::Str(s)] | [Tok::Ident(s)] => s.as_str(),
                _ => continue,
            };
            (k, &item[arrow + 2..])
        } else if let Some(colon) = item.iter().position(|x| *x == Tok::P(':')) {
            let k = match &item[..colon] {
                [Tok::Str(s)] | [Tok::Ident(s)] => s.as_str(),
                _ => continue,
            };
            (k, &item[colon + 1..])
        } else {
            continue;
        };
        parse_append_entry_assign(key, val, cfg);
    }
}

fn parse_append_with_block(body: &[Tok], cfg: &mut AppendConfig) {
    let mut i = 0;
    while i < body.len() {
        if body[i] == Tok::P('.')
            && let Some(Tok::Ident(field)) = body.get(i + 1)
            && body.get(i + 2) == Some(&Tok::P('='))
        {
            let end = stmt_end(body, i + 3);
            let rhs = &body[i + 3..end];
            // 处理 `.min = 0 if .min === void` 形式（只取 `if` 之前的值，且不覆盖用户已设的值）。
            let if_pos = rhs.iter().position(|x| matches!(x, Tok::Ident(w) if w == "if"));
            let val = if let Some(p) = if_pos { &rhs[..p] } else { rhs };
            parse_append_field_assign(field, val, cfg, if_pos.is_some());
            i = end;
        } else {
            i += 1;
        }
    }
}

fn parse_append_field_assign(field: &str, val: &[Tok], cfg: &mut AppendConfig, only_if_unset: bool) {
    match field {
        "min" => {
            if (!only_if_unset || cfg.min.is_none())
                && let [Tok::Int(v)] = val
            {
                cfg.min = Some(*v);
            }
        }
        "max" => {
            if (!only_if_unset || cfg.max.is_none())
                && let [Tok::Int(v)] = val
            {
                cfg.max = Some(*v);
            }
        }
        other => parse_append_entry_assign(other, val, cfg),
    }
}

fn parse_append_entry_assign(key: &str, val: &[Tok], cfg: &mut AppendConfig) {
    if key == "min" || key == "max" {
        parse_append_field_assign(key, val, cfg, false);
        return;
    }
    let k = key.to_lowercase();
    if k.starts_with("patch_append") {
        match val {
            [Tok::Ident(w)] if w == "null" => {
                cfg.entries.insert(k, AppendEntry::Disabled);
            }
            [Tok::Str(s)] if !s.is_empty() => {
                cfg.entries.insert(k, AppendEntry::One(s.clone()));
            }
            [Tok::P('['), .., Tok::P(']')] if close(val, 0) + 1 == val.len() => {
                let items: Vec<String> =
                    split_top(&val[1..val.len() - 1], ',').into_iter().filter_map(|x| if let [Tok::Str(s)] = x { Some(s.clone()) } else { None }).collect();
                if !items.is_empty() {
                    cfg.entries.insert(k, AppendEntry::Many(items));
                }
            }
            _ => {}
        }
    } else if k.starts_with("folder_append") {
        match val {
            [Tok::Str(s)] if !s.is_empty() => {
                cfg.folders.insert(k, vec![s.clone()]);
            }
            [Tok::P('['), .., Tok::P(']')] if close(val, 0) + 1 == val.len() => {
                let items: Vec<String> =
                    split_top(&val[1..val.len() - 1], ',').into_iter().filter_map(|x| if let [Tok::Str(s)] = x { Some(s.clone()) } else { None }).collect();
                if !items.is_empty() {
                    cfg.folders.insert(k, items);
                }
            }
            _ => {}
        }
    }
}

/// 解析修订补丁正则（如 `^patch@r([1-9][0-9]*)\.xp3$`）为 `(前缀, 后缀)`。
fn parse_rev_regex(pat: &str) -> Option<(String, String)> {
    let s = pat.strip_prefix('^').unwrap_or(pat);
    let s = s.strip_suffix('$').unwrap_or(s);
    let open = s.find('(')?;
    let close_p = s[open + 1..].find(')')? + open + 1;
    let group = &s[open + 1..close_p];
    // 捕获组必须匹配数字修订号（如 `[1-9][0-9]*`、`[0-9]+`、`\d+`）。
    let is_digits = group.contains("0-9") || group.contains("\\d");
    if !is_digits {
        return None;
    }
    let unescape = |part: &str| -> String {
        let mut out = String::with_capacity(part.len());
        let mut chars = part.chars();
        while let Some(ch) = chars.next() {
            if ch == '\\'
                && let Some(next) = chars.next()
            {
                out.push(next);
            } else {
                out.push(ch);
            }
        }
        out.to_lowercase()
    };
    let prefix = unescape(&s[..open]);
    let suffix = unescape(&s[close_p + 1..]);
    if suffix.ends_with(".xp3") || !prefix.is_empty() { Some((prefix, suffix)) } else { None }
}

/// 从 `currev.ini` 文本里读当前修订号（跳过 UTF-8 BOM、注释与空白）。
fn parse_currev(text: &str) -> Option<i64> {
    let s = text.trim_start_matches('\u{FEFF}');
    for line in s.lines() {
        let l = line.split("//").next().unwrap_or(line).trim();
        if l.is_empty() {
            continue;
        }
        if let Ok(v) = l.trim_end_matches(';').trim().parse::<i64>() {
            return Some(v);
        }
    }
    None
}

/// 一句到哪里结束：顶层的 `;`、或下一句的开头（反编译出来的源码一句一行，都有 `;`）。
fn stmt_end(t: &[Tok], from: usize) -> usize {
    let mut depth = 0i32;
    for (k, x) in t.iter().enumerate().skip(from) {
        match x {
            Tok::P('(' | '[' | '{') => depth += 1,
            Tok::P(')' | ']' | '}') if depth == 0 => return k,
            Tok::P(')' | ']' | '}') => depth -= 1,
            Tok::P(';') if depth == 0 => return k,
            _ => {}
        }
    }
    t.len()
}

fn chop_ext(s: &str) -> String {
    let cut = s.rfind('.').filter(|&d| !s[d..].contains(['/', '\\', '>']));
    cut.map_or_else(|| s.to_owned(), |d| s[..d].to_owned())
}

fn leaf(s: &str) -> String {
    s.rsplit(['/', '\\', '>']).next().unwrap_or(s).to_owned()
}

// ---------------------------------------------------------------- 对到游戏里

/// `\0` 是一串数字：拼出来的样子和名字是否匹配，匹配时那串数字是多少（没有 `\0` 的是 0）。
fn matches(pattern: &str, name: &str) -> Option<u64> {
    let Some((head, tail)) = pattern.split_once('\0') else { return (pattern == name).then_some(0) };
    if tail.contains('\0') {
        return None;
    }
    let mid = name.strip_prefix(head)?.strip_suffix(tail)?;
    (!mid.is_empty() && mid.chars().all(|c| c.is_ascii_digit())).then(|| mid.parse().unwrap_or(0))
}

/// 一处挂载对应游戏里的哪些：封包（按数字从小到大）、封包内子目录或基础目录。游戏里没有的封包不挂（`useArchiveIfExists` 先查有没有）。
fn resolve(pattern: &str, archives: &[String]) -> Vec<Mount> {
    let p = pattern.replace('\\', "/").to_lowercase();
    let p = p.trim_start_matches("./");
    if let Some((arc, rest)) = p.split_once('>') {
        let mut hits: Vec<(u64, usize)> = archives
            .iter()
            .enumerate()
            .filter_map(|(i, n)| {
                // 写的是文件名（`System.arcPath` + 名字）时匹配封包的文件名。
                let shown = if arc.contains('/') { n.as_str() } else { n.rsplit('/').next().unwrap_or(n) };
                matches(arc, shown).map(|k| (k, i))
            })
            .collect();
        hits.sort_unstable();
        if rest.is_empty() {
            return hits.into_iter().map(|(_, i)| Mount::Archive(i)).collect();
        }
        let sub = rest.trim_start_matches('/');
        if sub.ends_with('/') && sub.len() > 1 && !sub.contains('\0') {
            return hits.into_iter().map(|(_, i)| Mount::ArchiveDir(i, sub.to_owned())).collect();
        }
        return Vec::new();
    }
    if p.ends_with('/') && p.len() > 1 && !p.contains('\0') && !p.contains(':') && !p.starts_with('/') { vec![Mount::Dir(p.to_owned())] } else { Vec::new() }
}

/// 解析修订补丁封包（如 `patch@r582.xp3`..`patch@r671.xp3`）：
/// - `multi == true`：挂载所有 `rev > currev` 的修订封包（升序）。
/// - `multi == false`：只挂载最高 `rev > currev` 的那一个，其余匹配的旧修订记入 `superseded`。
fn resolve_rev_patch(prefix: &str, suffix: &str, currev: i64, multi: bool, archives: &[String]) -> (Vec<Mount>, Vec<(usize, usize)>) {
    let mut matched: Vec<(i64, usize)> = archives
        .iter()
        .enumerate()
        .filter_map(|(i, n)| {
            let shown = n.rsplit('/').next().unwrap_or(n);
            let mid = shown.strip_prefix(prefix)?.strip_suffix(suffix)?;
            if mid.is_empty() || !mid.chars().all(|c| c.is_ascii_digit()) {
                return None;
            }
            let rev = mid.parse::<i64>().ok()?;
            Some((rev, i))
        })
        .collect();
    matched.sort_unstable();
    let active: Vec<(i64, usize)> = matched.iter().copied().filter(|(rev, _)| *rev > currev).collect();
    if active.is_empty() {
        return (Vec::new(), Vec::new());
    }
    if multi {
        return (active.into_iter().map(|(_, i)| Mount::Archive(i)).collect(), Vec::new());
    }
    let Some(&(_, win)) = active.last() else { return (Vec::new(), Vec::new()) };
    let sup: Vec<(usize, usize)> = matched.into_iter().filter(|&(_, i)| i != win).map(|(_, old)| (old, win)).collect();
    (vec![Mount::Archive(win)], sup)
}

/// 自动搜索路径表里一个文件名的一个候选：它在虚拟路径里的键（[`crate::game::Game::members`] 的写法）和成员。
pub type Candidate = (String, (usize, usize));

/// 自动搜索路径的表（`TVPRebuildAutoPathTable`）：按挂载的先后走，目录（基础存储里的，`base` 是它的封包）列出直接在它下面的
/// 文件、封包列出根或指定子目录下的成员（都不进子目录），以文件名为键；同一个文件名按挂载的先后记下各个候选，**最后一个生效**
/// （表里同名的后加的替换先加的）。`key(封包, 规范化的成员名)` 给成员在虚拟路径里的键；`map` 是按键生效的成员
/// （同一个存储里重名的只算最后一个）。
pub fn table(
    mounts: &[Mount], archives: &[Arc<Archive>], base: Option<usize>, key: impl Fn(usize, &str) -> String, map: &HashMap<String, (usize, usize)>,
) -> BTreeMap<String, Vec<Candidate>> {
    let mut out: BTreeMap<String, Vec<Candidate>> = BTreeMap::new();
    for m in mounts {
        let (a, dir) = match m {
            Mount::Dir(d) => match base {
                Some(b) => (b, d.as_str()),
                None => continue,
            },
            Mount::Archive(a) => (*a, ""),
            Mount::ArchiveDir(a, d) => (*a, d.as_str()),
        };
        let Some(arc) = archives.get(a) else { continue };
        for (i, e) in arc.entries.iter().enumerate().filter(|(_, e)| !e.notice) {
            let n = xp3::normal(&e.name);
            let Some(leaf) = n.strip_prefix(dir).filter(|l| !l.is_empty() && !l.contains('/')) else { continue };
            let k = key(a, &n);
            if map.get(&k) != Some(&(a, i)) {
                continue;
            }
            let list = out.entry(leaf.to_owned()).or_default();
            if !list.iter().any(|c| c.0 == k) {
                list.push((k, (a, i)));
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 照 KAGEX 的 `system/Initialize.tjs`（反编译出来的样子）写的挂载：包装函数、别名、数组循环、数字循环。
    const INIT: &str = r#"
function useArchiveIfExists(arg0) {
	with(Storages) {
		arg0 = .chopStorageExt(.extractStorageName(arg0));
	}
	var v0 = System.arcPath + arg0 + ".xp3";
	var v1 = archive_exists[arg0.toLowerCase()] = Storages.isExistentStorage(v0);
	if(v1) {
		Storages.addAutoPath(v0 + ">");
	}
	return v1;
}
function addArchive(arg0) {
	Storages.addAutoPath(arg0 + "/");
	return useArchiveIfExists(arg0);
}
{
	var v0 = addArchive;
	v0("system");
	var v1 = ["scn", "image", void];
	var v2 = 0;
	while(v2 < v1.count) {
		var v3 = v1[v2];
		if(v3 != "") {
			addArchive(v3);
		}
		v2++;
	}
}
useArchiveIfExists("patch.xp3");
{
	var v0 = 2;
	for(;;) {
		var v1 = System.arcPath + "patch" + v0 + ".xp3";
		if(Storages.isExistentStorage(v1)) {
			Storages.addAutoPath(v1 + ">");
		} else {
			break;
		}
		v0++;
	}
}
"#;

    fn run(files: &[(&str, &str)]) -> Vec<String> {
        let read = |n: &str| -> Result<String> {
            let want = xp3::normal(n);
            files.iter().find(|f| xp3::normal(f.0) == want).map(|f| f.1.to_owned()).with_context(|| n.to_owned())
        };
        let mut r = Run {
            read: &read,
            archive_names: &[],
            funcs: HashMap::new(),
            aliases: HashMap::new(),
            seen: HashSet::new(),
            missing: HashSet::new(),
            calling: HashSet::new(),
            called: HashSet::new(),
            user_calls: 0,
            out: Vec::new(),
            append_cfg: AppendConfig::default(),
            has_aftercall: false,
            pending_append: false,
            saw_append_script: false,
            emitted_append: false,
        };
        r.file("startup.tjs", 0).unwrap();
        r.out
            .iter()
            .filter_map(|p| match p {
                OutItem::Path(s) => Some(s.replace('\0', "#")),
                OutItem::RevPatch { .. } => None,
            })
            .collect()
    }

    #[test]
    fn mounts_are_evaluated_in_order() {
        let out = run(&[("startup.tjs", "Scripts.execStorage(\"system/Initialize.tjs\");\n"), ("system/Initialize.tjs", INIT)]);
        assert_eq!(out, ["system/", "system.xp3>", "scn/", "scn.xp3>", "image/", "image.xp3>", "patch.xp3>", "patch#.xp3>"], "{out:?}");
        let names = ["data.xp3", "patch10.xp3", "patch.xp3", "patch2.xp3", "scn.xp3"].map(str::to_owned);
        let mounts: Vec<Mount> = out.iter().map(|p| p.replace('#', "\0")).flat_map(|p| resolve(&p, &names)).collect();
        assert_eq!(
            mounts,
            [
                Mount::Dir("system/".into()),
                Mount::Dir("scn/".into()),
                Mount::Archive(4),
                Mount::Dir("image/".into()),
                Mount::Archive(2),
                Mount::Archive(3),
                Mount::Archive(1)
            ]
        );
    }

    #[test]
    fn plain_kag_calls() {
        let src = "function useArchiveIfExists(name) { var a = System.exePath + name; if(Storages.isExistentStorage(a)) Storages.addAutoPath(a + \">\"); }\n\
                   Storages.addAutoPath(\"scn/\"); // Storages.addAutoPath(\"old/\");\nuseArchiveIfExists(\"patch.xp3\");\n";
        assert_eq!(run(&[("startup.tjs", src)]), ["scn/", "patch.xp3>"]);
    }

    #[test]
    fn helpers() {
        assert_eq!(matches("patch\0.xp3", "patch12.xp3"), Some(12));
        assert_eq!(matches("patch\0.xp3", "patch.xp3"), None);
        assert_eq!(chop_ext("a/b.xp3"), "a/b");
        assert_eq!(leaf("x/y.xp3"), "y.xp3");
        assert_eq!(parse_rev_regex(r"^patch@r([1-9][0-9]*)\.xp3$"), Some(("patch@r".into(), ".xp3".into())));
        assert_eq!(parse_currev("\u{FEFF}// rev\n575\n"), Some(575));
        // 正则字面量（含 // 和引号）、多跳别名链、保序去重。
        let src = "var r = /https?:\\/\\//g; var q = /\"/;\n\
                   function addArc(n) { Storages.addAutoPath(n + \">\"); }\n\
                   var a1 = addArc; var a2 = a1;\n\
                   var list = [\"a.xp3\", \"b.xp3\", \"a.xp3\"];\n\
                   a2(list[i]);\n";
        assert_eq!(run(&[("startup.tjs", src)]), ["a.xp3>", "b.xp3>"]);
    }

    /// 现代 KAGEX：`Storages.tjs`（位于 `main/`）、`setupSubFolders`、`patch@r*.xp3` + `currev.ini`（v0=0 仅挂最高修订 / v0=1 全挂）、
    /// 以及 `AppendDataConfig` + `append_init.tjs` + `patch_aftercall` 延迟挂载顺序。
    #[test]
    fn kagex_storages_rev_and_append_patches() {
        let init_src = |v0: i64| {
            format!(
                r#"
function useArchiveIfExists(arg0) {{
	with(Storages) {{ arg0 = .chopStorageExt(.extractStorageName(arg0)); }}
	var v0 = System.arcPath + arg0 + ".xp3";
	if(Storages.isExistentStorage(v0)) {{ Storages.addAutoPath(v0 + ">"); }}
}}
function addArchive(arg0) {{
	Storages.addAutoPath(arg0 + "/");
	return useArchiveIfExists(arg0);
}}
addArchive("sysscn");
addArchive("main");
addArchive("scn");
var patch_aftercall = [];
if(Storages.isExistentStorage("Storages.tjs")) {{
	Scripts.execStorage("Storages.tjs");
}}
try {{
	var v0 = {v0};
	var v1 = System.arcPath;
	var v2 = Storages.dirlist(v1);
	var v3;
	var v4 = -1;
	var v5 = /^patch@r([1-9][0-9]*)\.xp3$/;
	for(var v6 = v2.count - 1; v6 >= 0; v6--) {{
		var v7 = (string v2[v6]).toLowerCase();
		if(v5.test(v7)) {{
			var v8 = +v5.matches[1];
			if(v0) {{
				v3.add([v8, v7]);
			}} else if(v8 > v4) {{
				v3 = v7;
				v4 = v8;
			}}
		}}
	}}
	if(v3 !== void) {{
		var v6 = -1;
		var v7 = "currev.ini";
		if(Storages.isExistentStorage(v7)) {{
			v6 = +Scripts.evalStorage(v7);
		}}
		for(var v8 = 0; v8 < v3.count; v8++) {{
			Storages.addAutoPath(v1 + v3[v8][1] + ">");
		}}
	}}
}} catch {{ }}
{{
	var v0 = patch_aftercall.count;
}}
"#
            )
        };
        let storages = r#"
addArchive("voice2");
setupSubFolders(["uipsd/func", "live2d/l2d"]);
var AppendDataConfig = %[ "patch_append88" => "patch_dmmcloud" ];
KAGLoadScript("append_init.tjs");
"#;
        let append_init = r#"
with(AppendDataConfig) {
	.min = 0 if .min === void;
	.max = 99 if .max === void;
	.procxp3 = function(arg0, arg1) {
		var v0 = "patch_append" + string arg0;
	};
}
var v0 = function() { useArchiveIfExists("patch_append" + 1 + ".xp3"); };
patch_aftercall.add(v0);
"#;
        let archives = ["data.xp3", "scn.xp3", "voice2.xp3", "patch@r582.xp3", "patch@r663.xp3", "patch@r671.xp3", "patch_append1.xp3", "patch_dmmcloud.xp3"]
            .map(str::to_owned);

        // v0 = 0：只挂最高修订 patch@r671，r582 / r663 记为 superseded；随后经 patch_aftercall 挂 patch_append1 与重命名的 patch_dmmcloud。
        let init0 = init_src(0);
        let files = [
            ("startup.tjs", "Scripts.execStorage(\"system/Initialize.tjs\");"),
            ("system/Initialize.tjs", init0.as_str()),
            ("main/Storages.tjs", storages),
            ("sysscn/append_init.tjs", append_init),
            ("currev.ini", "575\r\n"),
        ];
        let read = |n: &str| -> Result<String> {
            let want = xp3::normal(n);
            files.iter().find(|f| xp3::normal(f.0) == want).map(|f| f.1.to_owned()).with_context(|| n.to_owned())
        };
        let res = eval_scripts(&read, &archives).unwrap();
        assert_eq!(res.superseded, vec![(3, 5), (4, 5)]);
        let pos_scn = res.mounts.iter().position(|m| *m == Mount::Archive(1)).unwrap();
        let pos_v2 = res.mounts.iter().position(|m| *m == Mount::Archive(2)).unwrap();
        let pos_r671 = res.mounts.iter().position(|m| *m == Mount::Archive(5)).unwrap();
        let pos_app1 = res.mounts.iter().position(|m| *m == Mount::Archive(6)).unwrap();
        let pos_dmm = res.mounts.iter().position(|m| *m == Mount::Archive(7)).unwrap();
        assert!(pos_scn < pos_v2 && pos_v2 < pos_r671 && pos_r671 < pos_app1 && pos_app1 < pos_dmm);
        assert!(res.mounts.contains(&Mount::Dir("live2d/l2d/".into())));
        assert!(res.mounts.contains(&Mount::Dir("uipsd/func/".into())));
        assert!(!res.mounts.contains(&Mount::Archive(3)) && !res.mounts.contains(&Mount::Archive(4)));

        // v0 = 1：递增挂载全部 > currev 的修订封包，无 superseded。
        let init1 = init_src(1);
        let files1 = [
            ("startup.tjs", "Scripts.execStorage(\"system/Initialize.tjs\");"),
            ("system/Initialize.tjs", init1.as_str()),
            ("main/Storages.tjs", storages),
            ("sysscn/append_init.tjs", append_init),
            ("currev.ini", "600\r\n"),
        ];
        let read1 = |n: &str| -> Result<String> {
            let want = xp3::normal(n);
            files1.iter().find(|f| xp3::normal(f.0) == want).map(|f| f.1.to_owned()).with_context(|| n.to_owned())
        };
        let res1 = eval_scripts(&read1, &archives).unwrap();
        assert!(res1.superseded.is_empty());
        assert!(!res1.mounts.contains(&Mount::Archive(3))); // 582 <= 600
        let pos_r663 = res1.mounts.iter().position(|m| *m == Mount::Archive(4)).unwrap();
        let pos_r671 = res1.mounts.iter().position(|m| *m == Mount::Archive(5)).unwrap();
        assert!(pos_r663 < pos_r671);
    }

    #[test]
    fn recursive_and_diamond_helpers_terminate_quickly() {
        let startup = r#"
function a(x) { b(x); b(x); b(x); }
function b(x) { c(x); c(x); c(x); }
function c(x) { d(x); d(x); d(x); }
function d(x) { e(x); e(x); e(x); }
function e(x) { super.e(x); Storages.addAutoPath(x); }
a("patch.xp3>");
"#;
        let archives = vec!["data.xp3".to_owned(), "patch.xp3".to_owned()];
        let read = |n: &str| -> Result<String> { if xp3::normal(n) == "startup.tjs" { Ok(startup.to_owned()) } else { bail!("missing {n}") } };
        let t0 = std::time::Instant::now();
        let res = eval_scripts(&read, &archives).unwrap();
        assert!(t0.elapsed() < std::time::Duration::from_millis(200), "took {:?}", t0.elapsed());
        assert_eq!(res.mounts, vec![Mount::Archive(1)]);
    }

    #[test]
    fn decompiled_append_init_mounts_custom_and_patch_prefixed_archives() {
        let startup = r#"
var AppendDataConfig = %[
    "patch_append0" => "adult",
    "patch_append10" => "locale_cn",
    "patch_append11" => "uncensored1",
];
Scripts.execStorage("append_init.tjs");
Storages.addAutoPath("evimage.xp3>");
"#;
        // 反编译后的 TJS2 字节码丢失局部变量名 `procxp3`，只剩 `AppendDataConfig` / `patch_append` / `addAutoPath`。
        let append_init = r#"
function init() {
    var v0 = AppendDataConfig;
    var v1 = "patch_append";
    Storages.addAutoPath(v1 + ".xp3>");
}
"#;
        let archives = vec![
            "data.xp3".to_owned(),
            "evimage.xp3".to_owned(),
            "adult.xp3".to_owned(),
            "locale_cn.xp3".to_owned(),
            "patch_locale_cn.xp3".to_owned(),
            "uncensored1.xp3".to_owned(),
            "patch_uncensored1.xp3".to_owned(),
            "patch_append1.xp3".to_owned(),
        ];
        let read = |n: &str| -> Result<String> {
            match xp3::normal(n).as_str() {
                "startup.tjs" => Ok(startup.to_owned()),
                "append_init.tjs" => Ok(append_init.to_owned()),
                _ => bail!("missing {n}"),
            }
        };
        let res = eval_scripts(&read, &archives).unwrap();
        let mounted: Vec<usize> = res
            .mounts
            .iter()
            .filter_map(|m| match m {
                Mount::Archive(i) => Some(*i),
                _ => None,
            })
            .collect();
        for (idx, arc) in archives.iter().enumerate().skip(1) {
            assert!(mounted.contains(&idx), "archive {arc} should be mounted: {mounted:?}");
        }
    }
}
