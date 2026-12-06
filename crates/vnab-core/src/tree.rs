//! 结构树视图模型：将 TOML / INI / 脚本按层级折叠为前序数组（`end` 为子树结束下标）。

use std::collections::HashSet;

use serde::{Deserialize, Serialize};

use crate::browse::{Table, TableKind};

/// 值那一列：文字，或子项个数（显示时按界面语言写“N 个字段 / N items”）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum Value {
    Text(String),
    Fields(usize),
    Items(usize),
    Ops(usize),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Node {
    pub depth: u16,
    /// 类型列：object / list / string / int / … ；脚本里是指令名。
    pub ty: String,
    pub name: String,
    pub value: Value,
    /// 注释列（脚本的原文注释、ini 的注释）。
    pub note: String,
    /// 子树结束位置（不含）；`end == 自己 + 1` 表示没有子节点。
    pub end: usize,
    /// 对应文本里的行（双击进修改模式）。
    pub line: Option<usize>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Tree {
    pub nodes: Vec<Node>,
    pub has_note: bool,
}

impl Node {
    pub fn container(&self, index: usize) -> bool {
        self.end > index + 1 || matches!(self.value, Value::Fields(_) | Value::Items(_) | Value::Ops(_))
    }

    pub fn value_text(&self) -> String {
        match &self.value {
            Value::Text(t) => t.clone(),
            // 没有注释列的树（TOML）：小对象的内容摘要接在后面。
            Value::Fields(n) if !self.note.is_empty() => format!("{} · {}", count(*n, "个字段", "field", "fields"), self.note),
            Value::Fields(n) => count(*n, "个字段", "field", "fields"),
            Value::Items(n) => count(*n, "项", "item", "items"),
            Value::Ops(n) => count(*n, "条", "entry", "entries"),
        }
    }
}

// ---------------------------------------------------------------- 建树

/// TOML 文本 → 树（解析失败显式返回错误，不静默退回）。
pub fn from_toml(text: &str) -> anyhow::Result<Tree> {
    let root: toml::Table = toml::from_str(text).map_err(|e| anyhow::anyhow!("{}", trf!("TOML 解析失败：{e}", "Failed to parse TOML: {e}")))?;
    let mut nodes = Vec::new();
    push_table(&mut nodes, 0, "root", &root);
    Ok(Tree { nodes, has_note: false })
}

fn short(s: &str) -> String {
    let mut out: String = s.chars().take(300).collect();
    if s.chars().nth(300).is_some() {
        out.push('…');
    }
    out.replace(['\r', '\n'], "⏎")
}

fn push_table(nodes: &mut Vec<Node>, depth: u16, name: &str, t: &toml::Table) {
    let at = nodes.len();
    // 只有几个简单值的小对象（如 pattern.items 的每一项）：值列顺便写出内容，不用展开也能看。
    let scalars = t.values().all(|v| !matches!(v, toml::Value::Table(_) | toml::Value::Array(_)));
    let note = if scalars && !t.is_empty() && t.len() <= 4 {
        t.iter()
            .map(|(k, v)| format!("{k} = {}", if let toml::Value::String(s) = v { format!("\"{}\"", short(s)) } else { v.to_string() }))
            .collect::<Vec<_>>()
            .join(", ")
    } else {
        String::new()
    };
    nodes.push(Node { depth, ty: "object".into(), name: name.to_owned(), value: Value::Fields(t.len()), note, end: 0, line: None });
    for (k, v) in t {
        push_value(nodes, depth + 1, k, v);
    }
    nodes[at].end = nodes.len();
}

fn push_value(nodes: &mut Vec<Node>, depth: u16, name: &str, v: &toml::Value) {
    let leaf =
        |ty: &str, value: String| Node { depth, ty: ty.into(), name: name.to_owned(), value: Value::Text(value), note: String::new(), end: 0, line: None };
    match v {
        toml::Value::Table(t) => push_table(nodes, depth, name, t),
        toml::Value::Array(a) => {
            let at = nodes.len();
            nodes.push(Node { depth, ty: "list".into(), name: name.to_owned(), value: Value::Items(a.len()), note: String::new(), end: 0, line: None });
            for (i, x) in a.iter().enumerate() {
                push_value(nodes, depth + 1, &format!("[{i}]"), x);
            }
            nodes[at].end = nodes.len();
        }
        toml::Value::String(s) => {
            nodes.push(leaf("string", format!("\"{}\"", short(s))));
            let i = nodes.len() - 1;
            nodes[i].end = nodes.len();
        }
        other => {
            let ty = match other {
                toml::Value::Integer(_) => "int",
                toml::Value::Float(_) => "float",
                toml::Value::Boolean(_) => "bool",
                _ => "date",
            };
            nodes.push(leaf(ty, other.to_string()));
            let i = nodes.len() - 1;
            nodes[i].end = nodes.len();
        }
    }
}

/// 表格 → 树：脚本按标签分组，ini 按节分组；message 不建树。
pub fn from_table(table: &Table) -> Option<Tree> {
    match table.kind {
        TableKind::Script => Some(script_tree(table)),
        TableKind::Kv => Some(ini_tree(table)),
        TableKind::Message | TableKind::Grid => None,
    }
}

/// 一组：(类型, 名字, 子行)。
struct Group {
    ty: &'static str,
    name: String,
    rows: Vec<usize>,
}

/// 存档点标签（`S12`）：每句台词一个，不拿来分组，显示在那条指令的字段列里。
fn save_point(label: &str) -> bool {
    label.strip_prefix('S').is_some_and(|d| !d.is_empty() && d.bytes().all(|b| b.is_ascii_digit()))
}

fn script_tree(table: &Table) -> Tree {
    let mut groups: Vec<Group> = Vec::new();
    for (i, r) in table.rows.iter().enumerate() {
        let directive = r.op.starts_with('.');
        let new = if !r.label.is_empty() && !save_point(&r.label) {
            // 跳转目标：新的一段代码。
            Some(Group { ty: "label", name: r.label.clone(), rows: Vec::new() })
        } else if !directive && groups.last().is_none_or(|g| g.ty == "header" || g.ty == "section") {
            Some(Group { ty: "code", name: "code".into(), rows: Vec::new() })
        } else if directive && groups.last().is_none_or(|g| g.name != r.op) {
            // 文件头的 .header/.sounds… 归到一组，结尾的 .save / .layers 各成一组。
            let head = groups.is_empty() || groups.last().is_some_and(|g| g.ty == "header");
            if head && groups.last().is_some_and(|g| g.ty == "header") {
                None
            } else {
                Some(Group { ty: if head { "header" } else { "section" }, name: if head { "header".into() } else { r.op.clone() }, rows: Vec::new() })
            }
        } else if groups.is_empty() {
            Some(Group { ty: "header", name: "header".into(), rows: Vec::new() })
        } else {
            None
        };
        if let Some(g) = new {
            groups.push(g);
        }
        if let Some(g) = groups.last_mut() {
            g.rows.push(i);
        }
    }
    let mut nodes = Vec::new();
    for g in groups {
        let at = nodes.len();
        nodes.push(Node {
            depth: 0,
            ty: g.ty.into(),
            name: g.name,
            value: Value::Ops(g.rows.len()),
            note: String::new(),
            end: 0,
            line: g.rows.first().map(|&i| table.rows[i].line),
        });
        for i in g.rows {
            let r = &table.rows[i];
            // 字段列：有存档点标签就写“偏移  S12”，否则只写偏移。
            let name = if r.label.is_empty() { r.pos.clone() } else { format!("{}  {}", r.pos, r.label) };
            nodes.push(Node {
                depth: 1,
                ty: r.op.clone(),
                name,
                value: Value::Text(r.args.clone()),
                note: r.comment.clone(),
                end: nodes.len() + 1,
                line: Some(r.line),
            });
        }
        nodes[at].end = nodes.len();
    }
    Tree { has_note: true, nodes }
}

fn ini_tree(table: &Table) -> Tree {
    let mut nodes: Vec<Node> = Vec::new();
    let mut open: Option<usize> = None;
    for r in &table.rows {
        if !r.label.is_empty() {
            if let Some(at) = open {
                nodes[at].end = nodes.len();
            }
            open = Some(nodes.len());
            let name = r.label.trim_start_matches('[').trim_end_matches(']').to_owned();
            nodes.push(Node { depth: 0, ty: "section".into(), name, value: Value::Fields(0), note: r.comment.clone(), end: 0, line: Some(r.line) });
            continue;
        }
        let depth = u16::from(open.is_some());
        let n = nodes.len();
        nodes.push(Node {
            depth,
            ty: "key".into(),
            name: r.op.clone(),
            value: Value::Text(r.args.clone()),
            note: r.comment.clone(),
            end: n + 1,
            line: Some(r.line),
        });
        if let Some(at) = open
            && let Value::Fields(k) = &mut nodes[at].value
        {
            *k += 1;
        }
    }
    if let Some(at) = open {
        nodes[at].end = nodes.len();
    }
    Tree { has_note: true, nodes }
}

impl Tree {
    /// 仅展开 `open` 中节点时当前可见的行索引。
    #[must_use]
    pub fn visible(&self, open: &HashSet<usize>) -> Vec<usize> {
        let mut out = Vec::new();
        let mut i = 0;
        while let Some(n) = self.nodes.get(i) {
            out.push(i);
            i = if n.end > i + 1 && !open.contains(&i) { n.end } else { i + 1 };
        }
        out
    }

    /// 单个节点用于全文搜索的拼接文本。
    #[must_use]
    pub fn node_text(&self, i: usize) -> String {
        self.nodes.get(i).map_or_else(String::new, |n| format!("{} {} {} {}", n.ty, n.name, n.value_text(), n.note))
    }
}

/// 按当前界面语言格式化复数计数（`N 个字段` / `1 field` / `N fields`）。
fn count(n: usize, zh: &str, one: &str, many: &str) -> String {
    if crate::i18n::zh() {
        format!("{n} {zh}")
    } else if n == 1 {
        format!("1 {one}")
    } else {
        format!("{n} {many}")
    }
}
