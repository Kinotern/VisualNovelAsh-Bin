//! 脚本驱动的运行期文件覆盖规则提取器（KiriKiri 2 / Z + KAGEX）：
//!
//! 除原生 `Storages.addAutoPath` 同名覆盖外，许多非传统补丁包（如 Steam R18 补丁、DLC 追加包、
//! 反和谐包）在运行期通过脚本钩子或映射表重定向资源。本模块严格遵循“**先解析脚本、再按证据建立
//! `update`**”的原则——不凭文件名猜测，全部通过 TJS 语法树 / TJS2 反编译语法树（自动忽略注释与
//! 未激活预处理分支）核实规则与开关后才启用：
//!
//! 1. **`append_replace*.txt`**：仅当已加载脚本中实际调用 `loadConfigFile("append_replace*")` 并注入
//!    `KAGParser.loadScenario` / `StorageData`（或写入 `AppendFileReplaceMap`）时启用；
//! 2. **脚本条件前缀替换**：仅当 AST 同时证实对应 `SystemConfig.<Flag>` 开关为真，且目标函数/钩子
//!    （如 `FilterXScene`、`objectHookInjection(KAGWorldPlugin, "_getImageName")`）未注释、真实返回
//!    `<prefix> + file` 时，提取字面量前缀并启用（运行期多语言尾缀 `_cn`/`_en` 不作为无条件覆盖）；
//! 3. **`imagediffmap*.txt` / `imagenamemap*.txt`**：仅当脚本中存在 `loadImageDiffMap` / `loadImageNameMap`
//!    调用且对应映射表存在时启用；
//! 4. **同基名跨扩展名图像覆盖**：依据脚本（`getExistImageName` / `getExistImageNameForLayer` /
//!    `diffimage*.tjs` / `psdlayer.tjs`）与引擎内置无扩展名图像加载器证实的图像扩展名族，仅在同一自动搜索
//!    路径表中跨不同封包且高挂载优先级取代低优先级时生效。

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::Path;
use std::sync::Arc;

use vnab_core::encoding::Codepage;

use crate::autopath::{Candidate, Mount};
use crate::game::{ext_of, rel_slash};
use crate::tjs::ast::{Arg, Args, Binary, Expr, Function, Stmt, Unary, Value};
use crate::{text, tjs, tjs2, xp3};

/// 覆盖关系的脚本依据（供虚拟路径 `update` 提示与属性栏溯源展示）。
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum OverrideReason {
    /// KiriKiri 原生 `Storages.addAutoPath` 同名同扩展名替换。
    AutoPath,
    /// 同基名跨扩展名图像覆盖（按自动搜索路径优先级与引擎无扩展名读图机制）。
    CrossExtImage { base_leaf: String },
    /// `append_replace*.txt` 异名文件替换表（由 `append_setup_*.tjs` 等脚本挂钩证实）。
    AppendReplace { table: String, base_leaf: String },
    /// 脚本条件前缀重定向（如 `custom.tjs` 中未注释且对应开关启用的 `FilterXScene` / `_getImageName` 钩子）。
    ScriptPrefix { script: String, hook: String, prefix: String, base_leaf: String },
    /// `imagediffmap*.txt` / `imagenamemap*.txt` 图像重定向（由 `world.tjs` 等脚本调用证实）。
    ImageMap { table: String, target: String, layer: Option<String> },
}

impl OverrideReason {
    /// 虚拟路径中生效 `update` 项的来源详情。
    pub fn describe_winner(&self, engine_path: &str) -> String {
        match self {
            OverrideReason::AutoPath => {
                trf!("来自 {engine_path}（经自动搜索路径按文件名替换）", "from {engine_path} (replaces by file name through the auto path)")
            }
            OverrideReason::CrossExtImage { base_leaf } => trf!(
                "来自 {engine_path}（按搜索路径优先级跨扩展名覆盖 {base_leaf}）",
                "from {engine_path} (cross-extension override of {base_leaf} by mount priority)"
            ),
            OverrideReason::AppendReplace { table, base_leaf } => {
                trf!("来自 {engine_path}（经 {table} 替换 {base_leaf}）", "from {engine_path} (replaces {base_leaf} via {table})")
            }
            OverrideReason::ScriptPrefix { script, hook, prefix, base_leaf } => trf!(
                "来自 {engine_path}（经 {script} {hook} 前缀 \"{prefix}\" 替换 {base_leaf}）",
                "from {engine_path} (replaces {base_leaf} via {script} {hook} prefix \"{prefix}\")"
            ),
            OverrideReason::ImageMap { table, target, layer } => match layer {
                Some(l) => trf!("经 {table} 重定向至 {target}（图层 {l}）", "redirected to {target} (layer {l}) via {table}"),
                None => trf!("经 {table} 重定向至 {target}", "redirected to {target} via {table}"),
            },
        }
    }

    /// 属性栏 `update` 覆盖链的简短规则注记（原生同名覆盖无需额外注记，返回 `None`）。
    pub fn short_note(&self) -> Option<String> {
        match self {
            OverrideReason::AutoPath => None,
            OverrideReason::CrossExtImage { base_leaf } => Some(trf!("跨扩展名覆盖 {base_leaf}", "cross-ext override of {base_leaf}")),
            OverrideReason::AppendReplace { table, base_leaf } => Some(trf!("经 {table} 替换 {base_leaf}", "via {table} replacing {base_leaf}")),
            OverrideReason::ScriptPrefix { script, hook, prefix, base_leaf } => {
                Some(trf!("经 {script} {hook} 前缀 \"{prefix}\" 替换 {base_leaf}", "via {script} {hook} \"{prefix}\" replacing {base_leaf}"))
            }
            OverrideReason::ImageMap { table, target, layer } => Some(match layer {
                Some(l) => trf!("经 {table} 重定向至 {target} 图层 {l}", "via {table} -> {target} layer {l}"),
                None => trf!("经 {table} 重定向至 {target}", "via {table} -> {target}"),
            }),
        }
    }
}

/// 经脚本 AST 核实启用的前缀重定向规则。
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct PrefixRule {
    pub script: String,
    pub hook: String,
    pub prefix: String,
    /// 场景替换限定的扩展名（如 `".scn"` / `".ks"`）；图像替换为空串。
    pub ext: String,
}

/// 从游戏已加载脚本提取并经开关/语法树证实的覆盖规则集合（可序列化存入分析缓存）。
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ScriptRules {
    /// `append_replace*.txt` 规则是否经脚本挂钩证实启用。
    pub append_replace_enabled: bool,
    /// 经脚本 AST 与开关证实启用的场景前缀替换。
    pub scene_prefixes: Vec<PrefixRule>,
    /// 经脚本 AST 与开关证实启用的图像前缀替换。
    pub image_prefixes: Vec<PrefixRule>,
    /// `loadImageDiffMap("imagediffmap")` 在脚本中是否调用。
    pub image_diff_map_enabled: bool,
    /// `loadImageNameMap("imagenamemap")` 在脚本中是否调用。
    pub image_name_map_enabled: bool,
    /// 脚本与引擎内置无扩展名图像加载器证实的图像扩展名族（不含前导点，小写）。
    pub cross_ext_image_exts: Vec<String>,
}

/// KiriKiri 引擎内核（`TVPLoadGraphic`）原生支持的无扩展名位图扩展名族。
pub(crate) const CORE_IMAGE_EXTS: [&str; 10] = ["bmp", "dib", "jpeg", "jpg", "jif", "png", "tlg", "tlg5", "tlg6", "jxr"];

/// 扫描已挂载且生效的脚本成员，经 TJS AST 提取并核实本游戏真实启用的覆盖规则。
///
/// 仅在对应映射表/脚本存在时才按需解析大型字节码脚本（如 `world.tjs`），保持开包延迟可忽略。
pub fn analyze(archives: &[Arc<xp3::Archive>], active_map: &HashMap<String, (usize, usize)>, encoding: Option<Codepage>) -> ScriptRules {
    let mut rules = ScriptRules::default();
    let mut has_append_replace_file = false;
    let mut has_image_diff_map_file = false;
    let mut has_image_name_map_file = false;
    let mut has_diffimage_script = false;
    let mut has_psdlayer_script = false;

    // 1. 收集候选脚本成员并统计是否存在映射表文件（按需触发大型脚本解析）。
    let mut small_scripts: Vec<(String, (usize, usize))> = Vec::new();
    let mut world_scripts: Vec<(String, (usize, usize))> = Vec::new();
    for &at @ (a, i) in active_map.values() {
        let Some(e) = archives.get(a).and_then(|arc| arc.entries.get(i)) else { continue };
        let leaf = e.name.rsplit('/').next().unwrap_or(&e.name);
        let low = leaf.to_ascii_lowercase();
        let ext = ext_of(&low);
        if ext == "txt" || ext == "csv" {
            let stem = low.rsplit_once('.').map_or(low.as_str(), |x| x.0);
            if is_numbered_config(stem, "append_replace") {
                has_append_replace_file = true;
            } else if is_numbered_config(stem, "imagediffmap") {
                has_image_diff_map_file = true;
            } else if is_numbered_config(stem, "imagenamemap") {
                has_image_name_map_file = true;
            }
            continue;
        }
        if ext != "tjs" {
            continue;
        }
        if low.starts_with("diffimage") {
            has_diffimage_script = true;
        }
        if low == "psdlayer.tjs" {
            has_psdlayer_script = true;
        }
        let is_setup = low == "custom.tjs"
            || low == "config.tjs"
            || low == "startup.tjs"
            || low == "initialize.tjs"
            || low == "utils.tjs"
            || low == "override.tjs"
            || low == "append_init.tjs"
            || low.starts_with("append_setup_")
            || low.starts_with("diffimage");
        if is_setup {
            small_scripts.push((leaf.to_owned(), at));
        } else if low == "world.tjs" || low == "kagenvironment.tjs" {
            world_scripts.push((leaf.to_owned(), at));
        }
    }
    // 确定性顺序：先 Config / custom / startup，再按编号排序的 append_setup_*，保证补丁对 SystemConfig 的赋值覆盖原版。
    small_scripts.sort_by(|a, b| {
        let rank = |name: &str| -> (u8, String) {
            let l = name.to_ascii_lowercase();
            let r = if l == "config.tjs" {
                0
            } else if l == "startup.tjs" || l == "initialize.tjs" {
                1
            } else if l == "custom.tjs" {
                2
            } else if l.starts_with("append_setup_") {
                3
            } else {
                4
            };
            (r, l)
        };
        rank(&a.0).cmp(&rank(&b.0))
    });

    // 2. 解析候选脚本 AST（自动去除注释与未生效的 `@if` 调试分支）。
    let mut parsed: Vec<(String, Vec<Stmt>)> = Vec::new();
    for (name, (a, i)) in small_scripts {
        if let Some(stmts) = parse_member_ast(archives, a, i, encoding) {
            parsed.push((name, stmts));
        }
    }
    if has_image_diff_map_file || has_image_name_map_file {
        for (name, (a, i)) in world_scripts {
            if let Some(stmts) = parse_member_ast(archives, a, i, encoding) {
                parsed.push((name, stmts));
            }
        }
    }

    // 3. 汇总所有脚本的 SystemConfig.<Flag> 布尔开关与布尔辅助函数（如 `checkAdult() => !!SystemConfig.XRated`）。
    let mut flags: HashMap<String, bool> = HashMap::new();
    let mut bool_helpers: HashMap<String, String> = HashMap::new();
    let mut all_funcs: HashMap<String, (&str, &Function)> = HashMap::new();
    for (name, stmts) in &parsed {
        collect_sysconfig_flags(stmts, &mut flags);
        collect_functions(stmts, name.as_str(), &mut all_funcs);
        collect_bool_helpers(stmts, &mut bool_helpers);
    }

    // 4. 提取经 AST 证实启用的规则。
    let mut image_exts: BTreeSet<String> = BTreeSet::new();
    let mut has_extless_loader = false;
    for (name, stmts) in &parsed {
        if has_append_replace_file && !rules.append_replace_enabled && proves_append_replace(stmts) {
            rules.append_replace_enabled = true;
        }
        if has_image_diff_map_file && !rules.image_diff_map_enabled && proves_named_call(stmts, "loadImageDiffMap", "imagediffmap") {
            rules.image_diff_map_enabled = true;
        }
        if has_image_name_map_file && !rules.image_name_map_enabled && proves_named_call(stmts, "loadImageNameMap", "imagenamemap") {
            rules.image_name_map_enabled = true;
        }
        for rule in extract_scene_prefix_rules(name, stmts, &flags, &bool_helpers) {
            if !rules.scene_prefixes.contains(&rule) {
                rules.scene_prefixes.push(rule);
            }
        }
        for rule in extract_image_prefix_rules(stmts, &all_funcs, &flags, &bool_helpers) {
            if !rules.image_prefixes.contains(&rule) {
                rules.image_prefixes.push(rule);
            }
        }
        if extract_loader_image_exts(stmts, &mut image_exts) {
            has_extless_loader = true;
        }
    }

    // KiriKiri 原生支持无扩展名位图加载；仅当脚本实际证实存在 `getExistImageName*` / `diffimage*` / `psdlayer` 证据时启用跨扩展名族。
    if has_extless_loader || has_diffimage_script || has_psdlayer_script {
        for e in CORE_IMAGE_EXTS {
            image_exts.insert(e.to_owned());
        }
        if has_diffimage_script {
            image_exts.insert("dref".to_owned());
        }
    }
    rules.cross_ext_image_exts = image_exts.into_iter().collect();
    rules
}

/// 判断不含扩展名的配置表基名是否为 `<base>` 或 `<base>_<数字>`（与 KAGEX `loadConfigFile` 追加规则一致）。
pub(crate) fn is_numbered_config(stem: &str, base: &str) -> bool {
    if stem == base {
        return true;
    }
    let Some(rest) = stem.strip_prefix(base).and_then(|r| r.strip_prefix('_')) else { return false };
    !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit())
}

/// 单个配置表：`(显示表名, (封包, 成员), 行列表)`。
pub(crate) type ConfigTable = (String, (usize, usize), Vec<Vec<String>>);

/// 读取 `<base>.{txt,csv}` 及 `<base>_<数字>.{txt,csv}` 映射表（按挂载/编号顺序返回，读/解码失败报错）。
pub(crate) fn read_config_tables(
    archives: &[Arc<xp3::Archive>], active_map: &HashMap<String, (usize, usize)>, encoding: Option<Codepage>, base: &str,
) -> anyhow::Result<Vec<ConfigTable>> {
    use anyhow::Context as _;
    type Hit = (bool, u64, String, (usize, usize), char);
    let mut hits: Vec<Hit> = Vec::new();
    for &at @ (a, i) in active_map.values() {
        let Some(e) = archives.get(a).and_then(|arc| arc.entries.get(i)) else { continue };
        let leaf = e.name.rsplit('/').next().unwrap_or(&e.name);
        let low = leaf.to_ascii_lowercase();
        let sep = match ext_of(&low).as_str() {
            "txt" => '\t',
            "csv" => ',',
            _ => continue,
        };
        let stem = low.rsplit_once('.').map_or(low.as_str(), |x| x.0);
        if stem == base {
            hits.push((false, 0, leaf.to_owned(), at, sep));
        } else if let Some(rest) = stem.strip_prefix(base).and_then(|r| r.strip_prefix('_'))
            && !rest.is_empty()
            && rest.bytes().all(|b| b.is_ascii_digit())
        {
            hits.push((true, rest.parse::<u64>().unwrap_or(u64::MAX), leaf.to_owned(), at, sep));
        }
    }
    hits.sort_by(|a, b| (a.0, a.1, &a.2).cmp(&(b.0, b.1, &b.2)));
    let mut out = Vec::new();
    for (_, _, table_name, at @ (a, i), sep) in hits {
        let raw = archives[a].read(i).with_context(|| table_name.clone())?;
        let dec = text::decode(&raw, encoding).with_context(|| table_name.clone())?;
        let rows: Vec<Vec<String>> = dec
            .text
            .trim_start_matches('\u{FEFF}')
            .lines()
            .filter(|l| {
                let t = l.trim();
                !t.is_empty() && !t.starts_with('#') && !t.starts_with("//")
            })
            .map(|l| l.split(sep).map(|c| c.trim().to_owned()).collect())
            .collect();
        if !rows.is_empty() {
            out.push((table_name, at, rows));
        }
    }
    Ok(out)
}

fn parse_member_ast(archives: &[Arc<xp3::Archive>], a: usize, i: usize, encoding: Option<Codepage>) -> Option<Vec<Stmt>> {
    let raw = archives.get(a)?.read(i).ok()?;
    if tjs2::is_tjs2(&raw) {
        return tjs::decompile::decompile_for_analysis(&raw, None).ok();
    }
    let dec = text::decode(&raw, encoding).ok()?;
    tjs::parser::script(&dec.text).ok()
}

fn eval_bool_literal(expr: &Expr) -> Option<bool> {
    match expr {
        Expr::Const(Value::Int(n)) => Some(*n != 0),
        Expr::Symbol(s) if s == "true" => Some(true),
        Expr::Symbol(s) if s == "false" => Some(false),
        Expr::Unary(Unary::Not, inner) => eval_bool_literal(inner).map(|b| !b),
        _ => None,
    }
}

fn sysconfig_flag_name(expr: &Expr) -> Option<&str> {
    match expr {
        Expr::Member(obj, field) if matches!(obj.as_ref(), Expr::Symbol(s) if s == "SystemConfig") => Some(field.as_str()),
        Expr::Member(obj, field) if matches!(obj.as_ref(), Expr::Member(g, s) if matches!(g.as_ref(), Expr::Global) && s == "SystemConfig") => {
            Some(field.as_str())
        }
        _ => None,
    }
}

fn collect_sysconfig_flags(stmts: &[Stmt], flags: &mut HashMap<String, bool>) {
    for stmt in stmts {
        match stmt {
            Stmt::Expr(e) => collect_sysconfig_flags_expr(e, false, flags),
            Stmt::Block(b) => collect_sysconfig_flags(b, flags),
            Stmt::With(target, body) => {
                let is_sys = matches!(target, Expr::Symbol(s) if s == "SystemConfig")
                    || matches!(target, Expr::Member(g, s) if matches!(g.as_ref(), Expr::Global) && s == "SystemConfig");
                if is_sys {
                    collect_sysconfig_flags_with(body, flags);
                } else {
                    collect_sysconfig_flags(std::slice::from_ref(body.as_ref()), flags);
                }
            }
            Stmt::If(_, then_s, else_s) => {
                collect_sysconfig_flags(std::slice::from_ref(then_s.as_ref()), flags);
                if let Some(el) = else_s {
                    collect_sysconfig_flags(std::slice::from_ref(el.as_ref()), flags);
                }
            }
            _ => {}
        }
    }
}

fn collect_sysconfig_flags_with(stmt: &Stmt, flags: &mut HashMap<String, bool>) {
    match stmt {
        Stmt::Expr(e) => collect_sysconfig_flags_expr(e, true, flags),
        Stmt::Block(b) => b.iter().for_each(|s| collect_sysconfig_flags_with(s, flags)),
        _ => {}
    }
}

fn collect_sysconfig_flags_expr(expr: &Expr, in_with: bool, flags: &mut HashMap<String, bool>) {
    if let Expr::Assign(None, lhs, rhs) = expr
        && let Some(val) = eval_bool_literal(rhs)
    {
        if let Some(flag) = sysconfig_flag_name(lhs) {
            flags.insert(flag.to_owned(), val);
        } else if in_with && let Expr::WithMember(flag) = lhs.as_ref() {
            flags.insert(flag.clone(), val);
        }
    }
}

fn collect_functions<'a>(stmts: &'a [Stmt], script: &'a str, out: &mut HashMap<String, (&'a str, &'a Function)>) {
    for stmt in stmts {
        match stmt {
            Stmt::Function(f) => {
                if let Some(name) = &f.name {
                    out.insert(name.clone(), (script, f));
                }
            }
            Stmt::Block(b) => collect_functions(b, script, out),
            Stmt::If(_, a, b) => {
                collect_functions(std::slice::from_ref(a.as_ref()), script, out);
                if let Some(el) = b {
                    collect_functions(std::slice::from_ref(el.as_ref()), script, out);
                }
            }
            _ => {}
        }
    }
}

fn peel_bool_cast(mut expr: &Expr) -> &Expr {
    loop {
        match expr {
            Expr::Unary(Unary::Not, inner) if matches!(inner.as_ref(), Expr::Unary(Unary::Not, _)) => {
                if let Expr::Unary(Unary::Not, next) = inner.as_ref() {
                    expr = next;
                }
            }
            Expr::Unary(Unary::Int, inner) => expr = inner,
            _ => return expr,
        }
    }
}

/// 识别 `function checkAdult() { return !!SystemConfig.XRated; }` 这类封装 `SystemConfig` 开关的布尔函数。
fn collect_bool_helpers(stmts: &[Stmt], out: &mut HashMap<String, String>) {
    for stmt in stmts {
        match stmt {
            Stmt::Function(f) if f.params.is_empty() => {
                let Some(name) = &f.name else { continue };
                if let [Stmt::Return(Some(ret))] = f.body.as_slice()
                    && let Some(flag) = sysconfig_flag_name(peel_bool_cast(ret))
                {
                    out.insert(name.clone(), flag.to_owned());
                }
            }
            Stmt::Block(b) => collect_bool_helpers(b, out),
            _ => {}
        }
    }
}

/// 对条件表达式做保守静态求值：`Some(true)` 表示开关明确启用，`Some(false)` 表示明确关闭，`None` 表示运行期未知。
fn eval_guard(expr: &Expr, flags: &HashMap<String, bool>, helpers: &HashMap<String, String>) -> Option<bool> {
    let e = peel_bool_cast(expr);
    if let Some(b) = eval_bool_literal(e) {
        return Some(b);
    }
    if let Expr::Unary(Unary::Not, inner) = e {
        return eval_guard(inner, flags, helpers).map(|b| !b);
    }
    if let Some(flag) = sysconfig_flag_name(e) {
        return Some(flags.get(flag).copied().unwrap_or(false));
    }
    if let Expr::Call(callee, Args::List(args)) = e
        && args.is_empty()
        && let Expr::Symbol(fn_name) = callee.as_ref()
        && let Some(flag) = helpers.get(fn_name)
    {
        return Some(flags.get(flag).copied().unwrap_or(false));
    }
    if let Expr::Binary(Binary::And, lhs, rhs) = e {
        let a = eval_guard(lhs, flags, helpers);
        let b = eval_guard(rhs, flags, helpers);
        return match (a, b) {
            (Some(false), _) | (_, Some(false)) => Some(false),
            (Some(true), Some(true)) => Some(true),
            (Some(true), None) | (None, Some(true)) => Some(true),
            (None, None) => None,
        };
    }
    None
}

fn contains_existent_check(expr: &Expr, ext_out: &mut Option<String>) -> bool {
    let mut found = false;
    expr.each(&mut |sub| {
        if let Expr::Call(callee, Args::List(args)) = sub {
            let is_exist = match callee.as_ref() {
                Expr::Member(_, m) => m == "isExistentStorage",
                Expr::Symbol(s) => s == "isExistentStorage",
                _ => false,
            };
            if is_exist {
                found = true;
                if let Some(Arg::Plain(Some(arg0))) = args.first() {
                    arg0.each(&mut |a| {
                        if let Expr::Const(Value::Str(s)) = a
                            && s.starts_with('.')
                            && s.len() >= 2
                        {
                            *ext_out = Some(s.to_ascii_lowercase());
                        }
                    });
                }
            }
        }
    });
    found
}

fn resolve_prefix_concat(expr: &Expr, file_param: &str, prefix_default: Option<(&str, &str)>) -> Option<String> {
    let Expr::Binary(Binary::Add, lhs, rhs) = expr else { return None };
    if !matches!(rhs.as_ref(), Expr::Symbol(s) if s == file_param) {
        return None;
    }
    match lhs.as_ref() {
        Expr::Const(Value::Str(s)) if !s.is_empty() => Some(s.clone()),
        Expr::Symbol(s) => prefix_default.filter(|(p, _)| *p == s).map(|(_, d)| d.to_owned()),
        _ => None,
    }
}

fn first_return_expr(stmt: &Stmt) -> Option<&Expr> {
    match stmt {
        Stmt::Return(Some(e)) => Some(e),
        Stmt::Block(b) => b.iter().find_map(first_return_expr),
        _ => None,
    }
}

/// 提取类似 `FilterXScene(file, prefix = "x_")` 的活跃场景前缀重定向函数。
fn extract_scene_prefix_rules(script: &str, stmts: &[Stmt], flags: &HashMap<String, bool>, helpers: &HashMap<String, String>) -> Vec<PrefixRule> {
    let mut out = Vec::new();
    for stmt in stmts {
        let Stmt::Function(f) = stmt else { continue };
        let Some(hook_name) = &f.name else { continue };
        let Some(file_param) = f.params.first().map(|p| p.name.as_str()) else { continue };
        let prefix_default: Option<(&str, &str)> = f.params.get(1).and_then(|p| match &p.default {
            Some(Expr::Const(Value::Str(s))) if !s.is_empty() => Some((p.name.as_str(), s.as_str())),
            _ => None,
        });
        for body_stmt in &f.body {
            if let Stmt::If(cond, then_s, _) = body_stmt
                && let Some(ret) = first_return_expr(then_s)
                && let Some(prefix) = resolve_prefix_concat(ret, file_param, prefix_default)
            {
                let mut ext = None;
                let checks_exist = contains_existent_check(cond, &mut ext);
                if checks_exist && eval_guard(cond, flags, helpers) == Some(true) {
                    out.push(PrefixRule { script: script.to_owned(), hook: hook_name.clone(), prefix, ext: ext.unwrap_or_default() });
                }
            }
        }
    }
    out
}

/// 识别 `objectHookInjection(%[ target: KAGWorldPlugin, method: "_getImageName", func: ... ])` 所调用的图像前缀替换钩子。
fn extract_image_prefix_rules(
    stmts: &[Stmt], all_funcs: &HashMap<String, (&str, &Function)>, flags: &HashMap<String, bool>, helpers: &HashMap<String, String>,
) -> Vec<PrefixRule> {
    let mut out = Vec::new();
    let mut called_helpers: Vec<String> = Vec::new();
    walk_stmts_all(stmts, &mut |stmt| {
        if let Stmt::Expr(expr) = stmt {
            expr.each(&mut |sub| {
                if let Expr::Call(callee, Args::List(args)) = sub
                    && matches!(callee.as_ref(), Expr::Symbol(s) if s == "objectHookInjection")
                    && let Some(Arg::Plain(Some(Expr::Dict(entries) | Expr::ConstDict(entries)))) = args.first()
                {
                    let mut is_world_plugin = false;
                    let mut is_get_image_name = false;
                    let mut func_expr: Option<&Function> = None;
                    for (k, v) in entries {
                        let key = match k {
                            Expr::Const(Value::Str(s)) | Expr::Symbol(s) => s.as_str(),
                            _ => continue,
                        };
                        match key {
                            "target" if matches!(v, Expr::Symbol(s) if s == "KAGWorldPlugin") => is_world_plugin = true,
                            "method" if matches!(v, Expr::Const(Value::Str(s)) if s == "_getImageName") => is_get_image_name = true,
                            "func" => {
                                if let Expr::Func(f) = v {
                                    func_expr = Some(f.as_ref());
                                }
                            }
                            _ => {}
                        }
                    }
                    if is_world_plugin
                        && is_get_image_name
                        && let Some(hook_fn) = func_expr
                    {
                        collect_direct_callees(&hook_fn.body, &mut called_helpers);
                    }
                }
            });
        }
    });
    // 沿调用链追两层（如 `_getImageName` 钩子 → `_checkAutoImageReplace` → `_checkAutoImageReplace_`）。
    let mut queue = called_helpers;
    let mut visited = BTreeSet::new();
    for _ in 0..3 {
        let mut next = Vec::new();
        for fn_name in queue {
            if !visited.insert(fn_name.clone()) {
                continue;
            }
            let Some(&(def_script, func)) = all_funcs.get(&fn_name) else { continue };
            if let Some(prefix) = extract_enabled_var_prefix(func, flags, helpers) {
                let rule = PrefixRule { script: def_script.to_owned(), hook: "_getImageName".to_owned(), prefix, ext: String::new() };
                if !out.contains(&rule) {
                    out.push(rule);
                }
            }
            collect_direct_callees(&func.body, &mut next);
        }
        queue = next;
    }
    out
}

fn collect_direct_callees(stmts: &[Stmt], out: &mut Vec<String>) {
    for stmt in stmts {
        stmt.each(&mut |e| {
            if let Expr::Call(callee, _) = e
                && let Expr::Symbol(name) = callee.as_ref()
            {
                out.push(name.clone());
            }
        });
    }
}

/// 在辅助函数体内寻找 `var pre = <guard> ? "<prefix>" : void` 且存在 `return pre + file` 的活跃逻辑。
fn extract_enabled_var_prefix(func: &Function, flags: &HashMap<String, bool>, helpers: &HashMap<String, String>) -> Option<String> {
    let file_param = func.params.first()?.name.as_str();
    let mut active_prefix_vars: HashMap<String, String> = HashMap::new();
    for stmt in &func.body {
        if let Stmt::Var(decls) = stmt {
            for (var_name, init) in decls {
                if let Some(Expr::Cond(cond, then_e, else_e)) = init {
                    let is_empty_else = matches!(else_e.as_ref(), Expr::Void | Expr::Const(Value::Null))
                        || matches!(else_e.as_ref(), Expr::Const(Value::Str(s)) if s.is_empty());
                    if is_empty_else
                        && let Expr::Const(Value::Str(lit)) = then_e.as_ref()
                        && !lit.is_empty()
                        && eval_guard(cond, flags, helpers) == Some(true)
                    {
                        active_prefix_vars.insert(var_name.clone(), lit.clone());
                    }
                }
            }
        }
    }
    if active_prefix_vars.is_empty() {
        return None;
    }
    // 证实该前缀变量在函数体内真实参与了 `return pre + file`。
    let mut confirmed: Option<String> = None;
    walk_stmts_all(&func.body, &mut |stmt| {
        if confirmed.is_some() {
            return;
        }
        if let Stmt::Return(Some(Expr::Binary(Binary::Add, lhs, rhs))) = stmt
            && matches!(rhs.as_ref(), Expr::Symbol(s) if s == file_param)
            && let Expr::Symbol(var) = lhs.as_ref()
            && let Some(lit) = active_prefix_vars.get(var)
        {
            confirmed = Some(lit.clone());
        }
    });
    confirmed
}

/// 证实脚本中存在 `loadConfigFile("append_replace*")` 并实际挂钩 `loadScenario` / `StorageData` 或写入 `AppendFileReplaceMap`。
fn proves_append_replace(stmts: &[Stmt]) -> bool {
    let mut loads_table = false;
    let mut hooks_loader = false;
    walk_stmts_all(stmts, &mut |stmt| {
        stmt.each(&mut |e| {
            if let Expr::Call(callee, Args::List(args)) = e {
                let cname = match callee.as_ref() {
                    Expr::Symbol(s) | Expr::Member(_, s) => s.as_str(),
                    _ => "",
                };
                if cname == "loadConfigFile"
                    && let Some(Arg::Plain(Some(Expr::Const(Value::Str(s))))) = args.first()
                    && s.to_ascii_lowercase().starts_with("append_replace")
                {
                    loads_table = true;
                }
                if cname == "objectHookInjection"
                    && let Some(Arg::Plain(Some(Expr::Dict(entries) | Expr::ConstDict(entries)))) = args.first()
                {
                    for (k, v) in entries {
                        let key = match k {
                            Expr::Const(Value::Str(s)) | Expr::Symbol(s) => s.as_str(),
                            _ => continue,
                        };
                        if key == "method" && matches!(v, Expr::Const(Value::Str(m)) if m == "loadScenario" || m == "StorageData") {
                            hooks_loader = true;
                        }
                    }
                }
            }
            if let Expr::Member(_, m) = e
                && m == "AppendFileReplaceMap"
            {
                hooks_loader = true;
            }
            if let Expr::Symbol(s) = e
                && s == "AppendFileReplaceMap"
            {
                hooks_loader = true;
            }
        });
    });
    loads_table && hooks_loader
}

/// 证实脚本中实际调用了 `<fn_name>("<arg_lit>")`（如 `loadImageDiffMap("imagediffmap")`）。
fn proves_named_call(stmts: &[Stmt], fn_name: &str, arg_lit: &str) -> bool {
    let mut hit = false;
    walk_stmts_all(stmts, &mut |stmt| {
        if hit {
            return;
        }
        stmt.each(&mut |e| {
            if let Expr::Call(callee, Args::List(args)) = e {
                let matches_fn = match callee.as_ref() {
                    Expr::Symbol(s) | Expr::Member(_, s) => s == fn_name,
                    _ => false,
                };
                if matches_fn
                    && let Some(Arg::Plain(Some(Expr::Const(Value::Str(s))))) = args.first()
                    && s.eq_ignore_ascii_case(arg_lit)
                {
                    hit = true;
                }
            }
        });
    });
    hit
}

/// 从 `Utils.tjs` 等脚本的 `getExistImageName` / `getExistImageNameForLayer` 提取无扩展名图像加载支持的扩展名。
fn extract_loader_image_exts(stmts: &[Stmt], out: &mut BTreeSet<String>) -> bool {
    let mut found = false;
    walk_stmts_all(stmts, &mut |stmt| {
        if let Stmt::Function(f) = stmt
            && let Some(name) = &f.name
            && (name == "getExistImageName" || name == "getExistImageNameForLayer")
        {
            found = true;
            walk_stmts_all(&f.body, &mut |s| {
                s.each(&mut |e| {
                    if let Expr::Call(callee, Args::List(args)) = e
                        && matches!(callee.as_ref(), Expr::Symbol(c) if c == "getExistFileNameAutoExtFill")
                    {
                        for arg in args.iter().skip(1) {
                            if let Arg::Plain(Some(Expr::Const(Value::Str(lit)))) = arg {
                                let ext = lit.trim().trim_start_matches('.').to_ascii_lowercase();
                                if !ext.is_empty() && ext.bytes().all(|b| b.is_ascii_alphanumeric()) {
                                    out.insert(ext);
                                }
                            }
                        }
                    }
                });
            });
        }
    });
    found
}

fn walk_stmts_all(stmts: &[Stmt], f: &mut dyn FnMut(&Stmt)) {
    for stmt in stmts {
        f(stmt);
        match stmt {
            Stmt::Function(func) => walk_stmts_all(&func.body, f),
            Stmt::Class(cls) => walk_stmts_all(&cls.body, f),
            Stmt::Property(prop) => {
                if let Some((_, s)) = &prop.setter {
                    walk_stmts_all(s, f);
                }
                if let Some(g) = &prop.getter {
                    walk_stmts_all(g, f);
                }
            }
            Stmt::Block(b) | Stmt::Switch(_, b) => walk_stmts_all(b, f),
            Stmt::If(_, a, b) => {
                walk_stmts_all(std::slice::from_ref(a.as_ref()), f);
                if let Some(el) = b {
                    walk_stmts_all(std::slice::from_ref(el.as_ref()), f);
                }
            }
            Stmt::While(_, b) | Stmt::DoWhile(b, _) | Stmt::With(_, b) => walk_stmts_all(std::slice::from_ref(b.as_ref()), f),
            Stmt::For(init, _, _, b) => {
                if let Some(i) = init {
                    walk_stmts_all(std::slice::from_ref(i.as_ref()), f);
                }
                walk_stmts_all(std::slice::from_ref(b.as_ref()), f);
            }
            Stmt::Try(a, _, b) => {
                walk_stmts_all(std::slice::from_ref(a.as_ref()), f);
                walk_stmts_all(std::slice::from_ref(b.as_ref()), f);
            }
            _ => {}
        }
    }
}

/// 应用脚本证实覆盖规则时使用的 VFS 状态上下文。
pub(crate) struct ApplyCtx<'a> {
    pub archives: &'a [Arc<xp3::Archive>],
    pub mounts: &'a [Mount],
    pub base: Option<usize>,
    pub root: &'a Path,
    pub encoding: Option<Codepage>,
    pub table: &'a BTreeMap<String, Vec<Candidate>>,
    pub map: &'a mut HashMap<String, (usize, usize)>,
    pub leaves: &'a mut HashMap<String, (usize, usize)>,
    pub placed: &'a mut HashMap<(usize, usize), String>,
    pub replaced: &'a mut HashMap<(usize, usize), (usize, usize)>,
    pub base_of: &'a mut HashMap<(usize, usize), (usize, usize)>,
    pub reasons: &'a mut HashMap<(usize, usize), OverrideReason>,
}

fn rank_of(mounts: &[Mount], archives: &[Arc<xp3::Archive>], base: Option<usize>, a: usize, i: usize) -> usize {
    let Some(e) = archives.get(a).and_then(|arc| arc.entries.get(i)) else { return 0 };
    let n = xp3::normal(&e.name);
    let mut best = 0usize;
    for (idx, m) in mounts.iter().enumerate() {
        let hit = match m {
            Mount::Dir(d) => base == Some(a) && n.strip_prefix(d.as_str()).is_some_and(|l| !l.is_empty() && !l.contains('/')),
            Mount::Archive(x) => *x == a && !n.contains('/'),
            Mount::ArchiveDir(x, d) => *x == a && n.strip_prefix(d.as_str()).is_some_and(|l| !l.is_empty() && !l.contains('/')),
        };
        if hit {
            best = idx + 1;
        }
    }
    best
}

fn leaf_name(name: &str) -> &str {
    name.rsplit('/').next().unwrap_or(name)
}

fn stem_low(name: &str) -> String {
    let l = xp3::normal(leaf_name(name));
    l.rsplit_once('.').map_or(l.clone(), |x| x.0.to_owned())
}

fn build_loc_to_key(map: &HashMap<String, (usize, usize)>) -> HashMap<(usize, usize), String> {
    map.iter().map(|(k, &loc)| (loc, k.clone())).collect()
}

fn move_override(
    ctx: &mut ApplyCtx<'_>, win_key: &str, win @ (wa, wi): (usize, usize), victims: &[(String, (usize, usize))], reason: OverrideReason,
    redirect_base_leaf: bool,
) {
    let Some((first_key, first_at @ (a0, i0))) = victims.first() else { return };
    let folder = |a: usize| if Some(a) == ctx.base { String::new() } else { format!("{}>/", rel_slash(ctx.root, &ctx.archives[a].path)) };
    for (vk, vat @ (ba, bi)) in victims {
        ctx.replaced.insert(*vat, win);
        ctx.map.remove(vk);
        let old_leaf_low = xp3::normal(leaf_name(&ctx.archives[*ba].entries[*bi].name));
        if redirect_base_leaf {
            ctx.leaves.insert(old_leaf_low, win);
        } else if ctx.leaves.get(&old_leaf_low) == Some(vat) {
            ctx.leaves.remove(&old_leaf_low);
        }
        ctx.reasons.insert(*vat, reason.clone());
    }
    ctx.map.remove(win_key);
    ctx.map.insert(first_key.clone(), win);
    let old_name = &ctx.archives[*a0].entries[*i0].name;
    let new_leaf = leaf_name(&ctx.archives[wa].entries[wi].name);
    let dir = old_name.rsplit_once('/').map_or(String::new(), |(d, _)| format!("{d}/"));
    ctx.placed.insert(win, format!("{}{dir}{new_leaf}", folder(*a0)));
    ctx.base_of.entry(win).or_insert(*first_at);
    ctx.reasons.insert(win, reason);
}

/// 将经脚本证实的 4 类覆盖规则依次写入虚拟路径表（`map`/`placed`/`replaced`/`base_of`/`reasons`）。
pub(crate) fn apply(rules: &ScriptRules, ctx: &mut ApplyCtx<'_>) -> anyhow::Result<()> {
    // 1. 同基名跨扩展名图像覆盖（仅限同一自动搜索路径表中、不同封包且高挂载优先级取代低优先级）。
    if !rules.cross_ext_image_exts.is_empty() {
        let ext_set: HashSet<&str> = rules.cross_ext_image_exts.iter().map(String::as_str).collect();
        let loc_to_key = build_loc_to_key(ctx.map);
        type StemCand = ((usize, usize), String, String, usize);
        let mut by_stem: BTreeMap<String, Vec<StemCand>> = BTreeMap::new();
        for (leaf, list) in ctx.table {
            let ext = ext_of(leaf);
            if !ext_set.contains(ext.as_str()) {
                continue;
            }
            let Some((_, win)) = list.last() else { continue };
            let win = *win;
            if ctx.replaced.contains_key(&win) {
                continue;
            }
            let Some(cur_key) = loc_to_key.get(&win) else { continue };
            let st = leaf.rsplit_once('.').map_or(leaf.as_str(), |x| x.0).to_owned();
            let rk = rank_of(ctx.mounts, ctx.archives, ctx.base, win.0, win.1);
            by_stem.entry(st).or_default().push((win, cur_key.clone(), ext, rk));
        }
        for cands in by_stem.into_values() {
            if cands.len() < 2 {
                continue;
            }
            let mut sorted = cands;
            sorted.sort_by_key(|&(loc, _, _, rk)| (rk, loc.0, loc.1));
            let Some((win, win_key, win_ext, win_rank)) = sorted.pop() else { continue };
            let victims: Vec<(String, (usize, usize))> = sorted
                .into_iter()
                .filter(|&(loc, _, ref ext, rk)| loc.0 != win.0 && ext != &win_ext && rk < win_rank)
                .map(|(loc, key, _, _)| (key, loc))
                .collect();
            if let Some((_, (a0, i0))) = victims.first() {
                let base_leaf = leaf_name(&ctx.archives[*a0].entries[*i0].name).to_owned();
                move_override(ctx, &win_key, win, &victims, OverrideReason::CrossExtImage { base_leaf }, false);
            }
        }
    }

    // 2. `append_replace*.txt` 异名文件替换表（仅当脚本实际挂钩 `loadScenario` / `StorageData` 时生效）。
    if rules.append_replace_enabled {
        let tables = read_config_tables(ctx.archives, ctx.map, ctx.encoding, "append_replace")?;
        for (table_name, _tbl_at, rows) in tables {
            for row in rows {
                let (Some(src_raw), Some(dst_raw)) = (row.first(), row.get(1)) else { continue };
                let src_low = xp3::normal(leaf_name(&src_raw.replace('\\', "/")));
                let dst_low = xp3::normal(leaf_name(&dst_raw.replace('\\', "/")));
                if src_low.is_empty() || dst_low.is_empty() || src_low == dst_low {
                    continue;
                }
                let active_matching = |want: &str, map: &HashMap<String, (usize, usize)>| -> Option<(String, (usize, usize))> {
                    map.iter()
                        .filter(|&(_, &(a, i))| xp3::normal(leaf_name(&ctx.archives[a].entries[i].name)) == want)
                        .max_by_key(|&(_, &(a, i))| (rank_of(ctx.mounts, ctx.archives, ctx.base, a, i), a, i))
                        .map(|(k, &loc)| (k.clone(), loc))
                };
                let (Some((win_key, win)), Some((base_key, base_at))) = (active_matching(&src_low, ctx.map), active_matching(&dst_low, ctx.map)) else {
                    continue;
                };
                if win == base_at {
                    continue;
                }
                let base_leaf = leaf_name(&ctx.archives[base_at.0].entries[base_at.1].name).to_owned();
                let reason = OverrideReason::AppendReplace { table: table_name.clone(), base_leaf };
                move_override(ctx, &win_key, win, &[(base_key, base_at)], reason, true);
            }
        }
    }

    // 3. 脚本条件前缀替换（如 `custom.tjs` 活跃的 `FilterXScene` 剧本前缀与 `_getImageName` 图像前缀）。
    for rule in &rules.scene_prefixes {
        let pref = rule.prefix.to_ascii_lowercase();
        let ext = rule.ext.to_ascii_lowercase();
        let snapshot: Vec<(String, (usize, usize), String)> = ctx
            .map
            .iter()
            .filter_map(|(k, &loc @ (a, i))| {
                let leaf_low = xp3::normal(leaf_name(&ctx.archives[a].entries[i].name));
                if leaf_low.starts_with(&pref) && (ext.is_empty() || leaf_low.ends_with(&ext)) { Some((k.clone(), loc, leaf_low)) } else { None }
            })
            .collect();
        for (win_key, win @ (wa, wi), win_leaf_low) in snapshot {
            if !ctx.map.contains_key(&win_key) {
                continue;
            }
            let Some(target_leaf) = win_leaf_low.strip_prefix(&pref) else { continue };
            let win_rank = rank_of(ctx.mounts, ctx.archives, ctx.base, wa, wi);
            let base_hit = ctx
                .map
                .iter()
                .filter(|&(_, &(ba, bi))| {
                    ba != wa
                        && xp3::normal(leaf_name(&ctx.archives[ba].entries[bi].name)) == target_leaf
                        && win_rank > rank_of(ctx.mounts, ctx.archives, ctx.base, ba, bi)
                })
                .max_by_key(|&(_, &(ba, bi))| (rank_of(ctx.mounts, ctx.archives, ctx.base, ba, bi), ba, bi))
                .map(|(k, &loc)| (k.clone(), loc));
            let Some((base_key, base_at @ (ba, bi))) = base_hit else { continue };
            let base_leaf = leaf_name(&ctx.archives[ba].entries[bi].name).to_owned();
            let reason = OverrideReason::ScriptPrefix { script: rule.script.clone(), hook: rule.hook.clone(), prefix: rule.prefix.clone(), base_leaf };
            move_override(ctx, &win_key, win, &[(base_key, base_at)], reason, true);
        }
    }

    if !rules.image_prefixes.is_empty() {
        let mut img_exts: HashSet<&str> = rules.cross_ext_image_exts.iter().map(String::as_str).collect();
        img_exts.extend(["pimg", "pbd", "webp", "gif", "dref"]);
        for rule in &rules.image_prefixes {
            let pref = rule.prefix.to_ascii_lowercase();
            let snapshot: Vec<(String, (usize, usize), String)> = ctx
                .map
                .iter()
                .filter_map(|(k, &loc @ (a, i))| {
                    let name = &ctx.archives[a].entries[i].name;
                    if !img_exts.contains(ext_of(name).as_str()) {
                        return None;
                    }
                    let st = stem_low(name);
                    st.starts_with(&pref).then(|| (k.clone(), loc, st))
                })
                .collect();
            for (win_key, win @ (wa, wi), win_stem) in snapshot {
                if !ctx.map.contains_key(&win_key) {
                    continue;
                }
                let Some(target_stem) = win_stem.strip_prefix(&pref) else { continue };
                let win_rank = rank_of(ctx.mounts, ctx.archives, ctx.base, wa, wi);
                let base_hit = ctx
                    .map
                    .iter()
                    .filter(|&(_, &(ba, bi))| {
                        let bname = &ctx.archives[ba].entries[bi].name;
                        ba != wa
                            && img_exts.contains(ext_of(bname).as_str())
                            && stem_low(bname) == target_stem
                            && win_rank > rank_of(ctx.mounts, ctx.archives, ctx.base, ba, bi)
                    })
                    .max_by_key(|&(_, &(ba, bi))| (rank_of(ctx.mounts, ctx.archives, ctx.base, ba, bi), ba, bi))
                    .map(|(k, &loc)| (k.clone(), loc));
                let Some((base_key, base_at @ (ba, bi))) = base_hit else { continue };
                let base_leaf = leaf_name(&ctx.archives[ba].entries[bi].name).to_owned();
                let reason = OverrideReason::ScriptPrefix { script: rule.script.clone(), hook: rule.hook.clone(), prefix: rule.prefix.clone(), base_leaf };
                move_override(ctx, &win_key, win, &[(base_key, base_at)], reason, false);
            }
        }
    }

    // 4. `imagediffmap*.txt` / `imagenamemap*.txt`（由 `world.tjs` 调用证实）：
    //    仅将旧包中被重定向接管的散图移出活跃表并标注 `ImageMap` 依据，不改动目标 `.pimg` 的自身虚拟路径位置。
    let mut map_exts: HashSet<&str> = rules.cross_ext_image_exts.iter().map(String::as_str).collect();
    map_exts.extend(["pimg", "pbd", "webp", "gif", "dref"]);
    // 映射表可能有上千行。先按图像基名索引活跃成员，避免每行都重新遍历整个 VFS。
    // 后续行仍须检查 ctx.map：前面的映射可能已经移除了某个候选。
    struct ImageCandidate {
        key: String,
        at: (usize, usize),
        rank: usize,
        layered: bool,
    }
    let mut by_image_stem: HashMap<String, Vec<ImageCandidate>> = HashMap::new();
    if rules.image_diff_map_enabled || rules.image_name_map_enabled {
        for (key, &at @ (a, i)) in ctx.map.iter() {
            let name = &ctx.archives[a].entries[i].name;
            let ext = ext_of(name);
            if !map_exts.contains(ext.as_str()) {
                continue;
            }
            by_image_stem.entry(stem_low(name)).or_default().push(ImageCandidate {
                key: key.clone(),
                at,
                rank: rank_of(ctx.mounts, ctx.archives, ctx.base, a, i),
                layered: ext == "pimg" || ext == "pbd",
            });
        }
    }
    for (enabled, base_name, is_diff_map) in [(rules.image_diff_map_enabled, "imagediffmap", true), (rules.image_name_map_enabled, "imagenamemap", false)] {
        if !enabled {
            continue;
        }
        let tables = read_config_tables(ctx.archives, ctx.map, ctx.encoding, base_name)?;
        for (table_name, (ma, mi), rows) in tables {
            let map_rank = rank_of(ctx.mounts, ctx.archives, ctx.base, ma, mi);
            for row in rows {
                let (Some(alias_raw), Some(target_raw)) = (row.first(), row.get(1)) else { continue };
                let alias = stem_low(alias_raw);
                let target = stem_low(target_raw);
                if alias.is_empty() || target.is_empty() || alias == target {
                    continue;
                }
                let target_hit = by_image_stem
                    .get(&target)
                    .into_iter()
                    .flatten()
                    .filter(|candidate| ctx.map.get(&candidate.key) == Some(&candidate.at))
                    .max_by_key(|candidate| (u8::from(candidate.layered), candidate.rank, candidate.at.0, candidate.at.1))
                    .map(|candidate| candidate.at);
                let Some(target_at @ (ta, ti)) = target_hit else { continue };
                let target_rank = rank_of(ctx.mounts, ctx.archives, ctx.base, ta, ti);
                let target_leaf = leaf_name(&ctx.archives[ta].entries[ti].name).to_owned();
                let layer = if is_diff_map && row.get(2).is_some_and(|op| op.eq_ignore_ascii_case("seton")) {
                    row.get(3).filter(|s| !s.is_empty()).cloned()
                } else {
                    None
                };
                let victims: Vec<(String, (usize, usize))> = by_image_stem
                    .get(&alias)
                    .into_iter()
                    .flatten()
                    .filter(|candidate| {
                        candidate.at.0 != ta
                            && ctx.map.get(&candidate.key) == Some(&candidate.at)
                            && (map_rank > candidate.rank || target_rank > candidate.rank)
                    })
                    .map(|candidate| (candidate.key.clone(), candidate.at))
                    .collect();
                for (vk, vat @ (ba, bi)) in victims {
                    ctx.replaced.insert(vat, target_at);
                    ctx.map.remove(&vk);
                    let old_leaf_low = xp3::normal(leaf_name(&ctx.archives[ba].entries[bi].name));
                    if ctx.leaves.get(&old_leaf_low) == Some(&vat) {
                        ctx.leaves.remove(&old_leaf_low);
                    }
                    ctx.reasons.insert(vat, OverrideReason::ImageMap { table: table_name.clone(), target: target_leaf.clone(), layer: layer.clone() });
                }
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn analyze_snippets(files: &[(&str, &str)]) -> ScriptRules {
        let dir = crate::samples::TempDir::new("override-rules");
        let entries: Vec<(&str, &[u8], bool)> = files.iter().map(|(n, s)| (*n, s.as_bytes(), false)).collect();
        let path = dir.0.join("data.xp3");
        crate::xp3::tests::create(&entries, &crate::keys::Scheme::Plain, &path);
        let g = crate::game::Game::open(Some(dir.0.clone()), None).unwrap();
        let active: HashMap<String, (usize, usize)> = g.members().into_iter().map(|(k, v)| (k.to_owned(), v)).collect();
        analyze(&g.archives, &active, Some(Codepage::Utf8))
    }

    #[test]
    fn commented_filter_x_scene_and_disabled_flag_do_not_activate() {
        let custom_commented = r#"
SystemConfig.XRated = true;
function checkAdult() { return !!SystemConfig.XRated; }
function FilterXScene(file, prefix = "x_") {
//	if (checkAdult() && Storages.isExistentStorage(prefix+file+".scn")) return prefix + file;
	return file;
}
"#;
        let rules = analyze_snippets(&[("main/custom.tjs", custom_commented)]);
        assert!(rules.scene_prefixes.is_empty(), "commented FilterXScene must not activate: {rules:?}");

        let custom_active_no_flag = r#"
function checkAdult() { return !!SystemConfig.XRated; }
function FilterXScene(file, prefix = "x_") {
	if (checkAdult() && Storages.isExistentStorage(prefix+file+".scn")) return prefix + file;
	return file;
}
"#;
        let rules2 = analyze_snippets(&[("main/custom.tjs", custom_active_no_flag)]);
        assert!(rules2.scene_prefixes.is_empty(), "XRated unset must not activate: {rules2:?}");

        let rules3 = analyze_snippets(&[("main/custom.tjs", custom_active_no_flag), ("append_setup_0.tjs", "SystemConfig.XRated = true;")]);
        assert_eq!(
            rules3.scene_prefixes,
            vec![PrefixRule { script: "custom.tjs".into(), hook: "FilterXScene".into(), prefix: "x_".into(), ext: ".scn".into() }]
        );
    }

    #[test]
    fn image_prefix_hook_ignores_runtime_locale_suffix() {
        let custom = r#"
function checkAdult() { return !!SystemConfig.XRated; }
function _checkAutoImageReplace(file, force) { return _checkAutoImageReplace_(file, CurrentLanguageTag); }
function _checkAutoImageReplace_(file, lang) {
	var post = (lang != "jp") ? ("_"+lang) : void;
	var pre  = checkAdult() ? "x_" : void;
	if (pre != "") return pre + file;
	if (post != "") return file + post;
}
objectHookInjection(%[ target:KAGWorldPlugin, method:"_getImageName", func:function (orig, name, *) {
	var r = orig(name, *);
	var repl = _checkAutoImageReplace((r != "") ? r : name);
	return (repl != "") ? repl : r;
} ]);
"#;
        let rules = analyze_snippets(&[("main/custom.tjs", custom), ("append_setup_0.tjs", "SystemConfig.XRated = true;")]);
        assert_eq!(
            rules.image_prefixes,
            vec![PrefixRule { script: "custom.tjs".into(), hook: "_getImageName".into(), prefix: "x_".into(), ext: String::new() }]
        );
    }

    #[test]
    fn append_replace_and_imagediffmap_require_script_proof() {
        // 只有表文件、没有脚本挂钩时绝不启用。
        let no_script = analyze_snippets(&[("append_replace_1.txt", "a_1.ks\ta.ks\n"), ("imagediffmap_11.txt", "a30w2\ta30\tseton\ta30w2\n")]);
        assert!(!no_script.append_replace_enabled);
        assert!(!no_script.image_diff_map_enabled);

        let with_scripts = analyze_snippets(&[
            ("append_replace_1.txt", "a_1.ks\ta.ks\n"),
            ("imagediffmap_11.txt", "a30w2\ta30\tseton\ta30w2\n"),
            (
                "append_setup_1.tjs",
                r#"
var map = &Storages.AppendFileReplaceMap = %[];
var list = loadConfigFile("append_replace.txt");
objectHookInjection(%[ target:KAGParser, method:"loadScenario", func:function (orig, file, *) { return orig(file, *); } ]);
"#,
            ),
            (
                "system/world.tjs",
                r#"
class KAGWorld {
	function init() { imageDiffMap = loadImageDiffMap("imagediffmap"); }
}
"#,
            ),
            (
                "system/Utils.tjs",
                r#"
function getExistImageNameForLayer(arg0) {
	return getExistFileNameAutoExtFill(arg0, "png", "tlg", "webp");
}
"#,
            ),
            ("system/diffimage2.tjs", ""),
        ]);
        assert!(with_scripts.append_replace_enabled);
        assert!(with_scripts.image_diff_map_enabled);
        assert!(with_scripts.cross_ext_image_exts.contains(&"webp".to_owned()));
        assert!(with_scripts.cross_ext_image_exts.contains(&"dref".to_owned()));
    }

    #[test]
    fn vfs_shows_script_proven_updates_with_provenance_for_all_four_rules() {
        let dir = crate::samples::TempDir::new("override-vfs-e2e");
        let px = crate::images::to_png(&crate::images::Image { width: 1, height: 1, rgba: vec![1, 2, 3, 255] }).unwrap();
        let startup = br#"
Storages.addAutoPath("fgimage/");
Storages.addAutoPath("scn/");
Storages.addAutoPath("image/");
Storages.addAutoPath("adult.xp3>");
Storages.addAutoPath("patch_append1.xp3>");
"#;
        let custom = br#"
function getExistImageName(name) {
	var exts = [".tlg", ".png"];
	return name;
}
function checkAdult() { return !!SystemConfig.XRated; }
function FilterXScene(file, prefix = "x_") {
	if (checkAdult() && Storages.isExistentStorage(prefix+file+".scn")) return prefix + file;
	return file;
}
function _checkAutoImageReplace(file, force) { return _checkAutoImageReplace_(file, CurrentLanguageTag); }
function _checkAutoImageReplace_(file, lang) {
	var pre = checkAdult() ? "x_" : void;
	if (pre != "") return pre + file;
}
objectHookInjection(%[ target:KAGWorldPlugin, method:"_getImageName", func:function (orig, name, *) {
	return _checkAutoImageReplace(name);
} ]);
"#;
        let world = br#"
class KAGWorld {
	function init() { imageDiffMap = loadImageDiffMap("imagediffmap"); }
}
"#;
        let setup_adult = b"SystemConfig.XRated = true;\n";
        let setup_append = br#"
var map = &Storages.AppendFileReplaceMap = %[];
var list = loadConfigFile("append_replace.txt");
objectHookInjection(%[ target:KAGParser, method:"loadScenario", func:function (orig, file, *) { return orig(file, *); } ]);
"#;
        let append_replace = b"sc02_1.txt.scn\tsc02.txt.scn\n";
        let diffmap = b"a30w2\ta30\tseton\ta30w2\na30w3\ta30w2\tseton\ta30w3\n";
        crate::xp3::tests::create(
            &[
                ("startup.tjs", startup, false),
                ("main/custom.tjs", custom, false),
                ("system/world.tjs", world, false),
                ("fgimage/hero_01.png", &px, false),
                ("scn/sc01.txt.scn", b"old1", false),
                ("scn/sc02.txt.scn", b"old2", false),
                ("image/st_01.png", &px, false),
                ("image/a30w2.png", &px, false),
                ("image/a30w3.png", &px, false),
            ],
            &crate::keys::Scheme::Plain,
            &dir.0.join("data.xp3"),
        );
        crate::xp3::tests::create(
            &[("append_setup_0.tjs", setup_adult, false), ("hero_01.tlg", &px, false), ("x_sc01.txt.scn", b"new1", false), ("x_st_01.png", &px, false)],
            &crate::keys::Scheme::Plain,
            &dir.0.join("adult.xp3"),
        );
        crate::xp3::tests::create(
            &[
                ("append_setup_1.tjs", setup_append, false),
                ("append_replace_1.txt", append_replace, false),
                ("imagediffmap_1.txt", diffmap, false),
                ("sc02_1.txt.scn", b"new2", false),
                ("a30.pimg", &px, false),
            ],
            &crate::keys::Scheme::Plain,
            &dir.0.join("patch_append1.xp3"),
        );
        let g = Arc::new(crate::game::Game::open(Some(dir.0.clone()), None).unwrap());
        let arc_idx = |name: &str| g.archives.iter().position(|a| a.name() == name).unwrap();
        let entry_idx = |a: usize, name: &str| g.archives[a].entries.iter().position(|e| e.name == name).unwrap();
        let (d, ad, ap) = (arc_idx("data.xp3"), arc_idx("adult.xp3"), arc_idx("patch_append1.xp3"));
        // 1) CrossExtImage: adult.xp3/hero_01.tlg overrides data.xp3/fgimage/hero_01.png
        let hero_win = (ad, entry_idx(ad, "hero_01.tlg"));
        assert!(g.shadowed(d, entry_idx(d, "fgimage/hero_01.png")));
        assert_eq!(g.placed(hero_win.0, hero_win.1), Some("fgimage/hero_01.tlg"));
        assert!(matches!(g.override_reason(hero_win.0, hero_win.1), Some(OverrideReason::CrossExtImage { .. })));
        // 2) ScriptPrefix (FilterXScene): adult.xp3/x_sc01.txt.scn overrides data.xp3/scn/sc01.txt.scn
        let sc1_win = (ad, entry_idx(ad, "x_sc01.txt.scn"));
        assert!(g.shadowed(d, entry_idx(d, "scn/sc01.txt.scn")));
        assert_eq!(g.placed(sc1_win.0, sc1_win.1), Some("scn/x_sc01.txt.scn"));
        assert!(matches!(g.override_reason(sc1_win.0, sc1_win.1), Some(OverrideReason::ScriptPrefix { hook, .. }) if hook == "FilterXScene"));
        // 3) ScriptPrefix (_getImageName): adult.xp3/x_st_01.png overrides data.xp3/image/st_01.png
        let st1_win = (ad, entry_idx(ad, "x_st_01.png"));
        assert!(g.shadowed(d, entry_idx(d, "image/st_01.png")));
        assert_eq!(g.placed(st1_win.0, st1_win.1), Some("image/x_st_01.png"));
        assert!(matches!(g.override_reason(st1_win.0, st1_win.1), Some(OverrideReason::ScriptPrefix { hook, .. }) if hook == "_getImageName"));
        // 4) AppendReplace: patch_append1.xp3/sc02_1.txt.scn overrides data.xp3/scn/sc02.txt.scn
        let sc2_win = (ap, entry_idx(ap, "sc02_1.txt.scn"));
        assert!(g.shadowed(d, entry_idx(d, "scn/sc02.txt.scn")));
        assert_eq!(g.placed(sc2_win.0, sc2_win.1), Some("scn/sc02_1.txt.scn"));
        assert!(matches!(g.override_reason(sc2_win.0, sc2_win.1), Some(OverrideReason::AppendReplace { .. })));
        // 5) ImageMap: data.xp3/image/a30w2.png redirected to patch_append1.xp3/a30.pimg
        let a30w2 = (d, entry_idx(d, "image/a30w2.png"));
        assert!(g.shadowed(a30w2.0, a30w2.1));
        assert!(matches!(g.override_reason(a30w2.0, a30w2.1), Some(OverrideReason::ImageMap { layer: Some(l), .. }) if l == "a30w2"));
        // 下一行指向已被第一行移走的 a30w2；索引必须核验活跃表，不能错误替换 a30w3。
        let a30w3 = (d, entry_idx(d, "image/a30w3.png"));
        assert!(!g.shadowed(a30w3.0, a30w3.1));
        // 6) VFS items under data.xp3/scn carry update badges for both x_sc01 and sc02_1!
        let scn_items = crate::browse::tree::vfs_items(&g, "data.xp3/scn", &[]);
        assert!(
            scn_items
                .iter()
                .any(|it| it.name == "x_sc01.txt.scn" && it.tag.origin.as_ref().is_some_and(|o| o.label == "update" && o.detail.contains("FilterXScene")))
        );
        assert!(
            scn_items
                .iter()
                .any(|it| it.name == "sc02_1.txt.scn"
                    && it.tag.origin.as_ref().is_some_and(|o| o.label == "update" && o.detail.contains("append_replace_1.txt")))
        );
    }

    #[test]
    #[ignore = "需要样本游戏（VNAB_KRKR_SAMPLES）"]
    fn samples_override_rules_and_option_a_gallery() {
        use vnab_core::engine::Gallery as _;
        let root = std::env::var("VNAB_KRKR_SAMPLES").map(std::path::PathBuf::from).unwrap_or_else(|_| crate::samples::root());
        let mut dirs: Vec<std::path::PathBuf> = std::fs::read_dir(&root).unwrap().flatten().map(|e| e.path()).filter(|p| p.is_dir()).collect();
        dirs.sort();
        for dir in dirs {
            let gname = dir.file_name().unwrap().to_string_lossy().into_owned();
            let g = Arc::new(crate::game::Game::open(Some(dir.clone()), None).unwrap());
            let mut by_kind: BTreeMap<&'static str, usize> = BTreeMap::new();
            for (a, arc) in g.archives.iter().enumerate() {
                for i in 0..arc.entries.len() {
                    if let Some(r) = g.override_reason(a, i)
                        && !g.shadowed(a, i)
                    {
                        let tag = match r {
                            OverrideReason::AutoPath => "AutoPath",
                            OverrideReason::CrossExtImage { .. } => "CrossExtImage",
                            OverrideReason::AppendReplace { .. } => "AppendReplace",
                            OverrideReason::ScriptPrefix { .. } => "ScriptPrefix",
                            OverrideReason::ImageMap { .. } => "ImageMap",
                        };
                        *by_kind.entry(tag).or_default() += 1;
                    }
                    if let Some(OverrideReason::ImageMap { .. }) = g.override_reason(a, i)
                        && g.shadowed(a, i)
                    {
                        *by_kind.entry("ImageMap(shadowed)").or_default() += 1;
                    }
                }
            }
            let v = crate::viewer::Viewer::new(&g).unwrap();
            let idx = v.index();
            let cg = idx.iter().find(|gr| gr.name == "CG").map(|gr| (gr.items.len(), gr.items.iter().map(|x| x.count.unwrap_or(1)).sum::<usize>()));
            let anim = idx.iter().find(|gr| gr.name == "Animated CG" || gr.name == "动画 CG").map(|gr| {
                let labels: Vec<String> = gr.items.iter().map(|x| format!("{}({})", x.label, x.count.unwrap_or(1))).collect();
                (gr.items.len(), gr.items.iter().map(|x| x.count.unwrap_or(1)).sum::<usize>(), labels)
            });
            println!("=== {gname} ===");
            println!(
                "  rules: append_replace={} diffmap={} namemap={} scene_pref={:?} img_pref={:?}",
                g.override_rules.append_replace_enabled,
                g.override_rules.image_diff_map_enabled,
                g.override_rules.image_name_map_enabled,
                g.override_rules.scene_prefixes,
                g.override_rules.image_prefixes
            );
            println!("  applied overrides: {by_kind:?}");
            println!("  CG={cg:?}");
            if let Some((ni, np, labels)) = anim {
                println!("  Animated CG=({ni}·{np}) items={:?}", &labels[..labels.len().min(20)]);
            }
        }
    }
}
