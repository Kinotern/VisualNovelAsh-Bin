//! FES 画面脚本的结构树（按 `#块` 与 if / else 嵌套折叠）。树模型在 vnab-core::tree。

use vnab_core::tree::{Node, Tree, Value};

/// FES 界面脚本 → 树：每个 `#头` 是一组；`#OBJECT 列…` 下面每行按列名拆开（`FILE=sys_config DISP=1 …`），
/// `#DEFINE` 下面每行是“类型 对象名”，执行块里的 `if / else / endif` 折成嵌套。
pub fn from_fes(lines: &[String]) -> Tree {
    let mut nodes: Vec<Node> = Vec::new();
    // 打开着、还没结束的节点（组、if、else）。
    let mut open: Vec<usize> = Vec::new();
    let mut columns: Vec<String> = Vec::new();
    let mut section = String::new();
    let mut in_comment = false;
    let close = |nodes: &mut Vec<Node>, at: usize| {
        let end = nodes.len();
        nodes[at].end = end;
        if matches!(nodes[at].value, Value::Ops(_)) {
            nodes[at].value = Value::Ops((at + 1..end).filter(|&k| nodes[k].depth == nodes[at].depth + 1).count());
        }
    };
    for (i, raw) in lines.iter().enumerate() {
        let t = raw.trim();
        // 反汇编文本里的排版注释（`;` 开头）、`.fes` 行不是脚本内容；`\;` 是原文里 `;` 开头的行。
        if t.is_empty() || t.starts_with(';') || t.starts_with(".fes") {
            continue;
        }
        let t = t.strip_prefix('\\').filter(|r| r.trim_start_matches('\\').starts_with(';')).unwrap_or(t);
        // 块注释 /* … */ 与行注释 // 单独成一行，淡色显示。
        if in_comment || t.starts_with("/*") || t.starts_with("//") {
            if t.starts_with("/*") || in_comment {
                in_comment = !t.contains("*/");
            }
            let depth = open.len() as u16;
            let n = nodes.len();
            nodes.push(Node {
                depth,
                ty: "//".into(),
                name: (i + 1).to_string(),
                value: Value::Text(String::new()),
                note: t.to_owned(),
                end: n + 1,
                line: Some(i),
            });
            continue;
        }
        if let Some(head) = t.strip_prefix('#') {
            while let Some(at) = open.pop() {
                close(&mut nodes, at);
            }
            let (name, args) = head.split_once(char::is_whitespace).unwrap_or((head, ""));
            section = name.to_owned();
            columns = args.split_whitespace().map(str::to_owned).collect();
            let ty = match name {
                "OBJECT" => "object",
                "DEFINE" => "define",
                "PRELOAD" => "preload",
                "SUBCOMMAND" => "subcommand",
                "MACRO" => "macro",
                "KEYBLOCK" => "keyblock",
                "INCLUDE" => "include",
                n if n.contains('.') => "event",
                _ => "block",
            };
            open.push(nodes.len());
            nodes.push(Node { depth: 0, ty: ty.into(), name: name.to_owned(), value: Value::Ops(0), note: args.trim().to_owned(), end: 0, line: Some(i) });
            continue;
        }
        let depth = open.len() as u16;
        let (first, rest) = t.split_once(char::is_whitespace).map_or((t, ""), |(a, b)| (a, b.trim()));
        let leaf = |ty: String, name: String, value: String| Node { depth, ty, name, value: Value::Text(value), note: String::new(), end: 0, line: Some(i) };
        match section.as_str() {
            "OBJECT" => {
                // 每个值配上列名；值比列多时多出来的原样接在后面。
                let vals: Vec<&str> = rest.split_whitespace().collect();
                let mut parts: Vec<String> = vals.iter().zip(&columns).map(|(v, c)| format!("{c}={v}")).collect();
                parts.extend(vals.iter().skip(columns.len()).map(|v| (*v).to_owned()));
                let n = nodes.len();
                nodes.push(Node { end: n + 1, ..leaf("object".into(), first.to_owned(), parts.join("  ")) });
                continue;
            }
            "DEFINE" => {
                let n = nodes.len();
                nodes.push(Node { end: n + 1, ..leaf(first.to_owned(), rest.to_owned(), String::new()) });
                continue;
            }
            _ => {}
        }
        let lower = first.to_ascii_lowercase();
        if lower == "endif" {
            if let Some(&at) = open.last()
                && matches!(nodes[at].ty.as_str(), "if" | "else")
            {
                open.pop();
                close(&mut nodes, at);
            }
            continue;
        }
        if lower == "else" {
            if let Some(&at) = open.last()
                && nodes[at].ty == "if"
            {
                open.pop();
                close(&mut nodes, at);
            }
            let depth = open.len() as u16;
            open.push(nodes.len());
            nodes.push(Node { depth, ty: "else".into(), name: (i + 1).to_string(), value: Value::Ops(0), note: String::new(), end: 0, line: Some(i) });
            continue;
        }
        if lower == "if" || lower.starts_with("if(") {
            let cond = t[2..].trim().to_owned();
            open.push(nodes.len());
            nodes.push(Node { depth, ty: "if".into(), name: (i + 1).to_string(), value: Value::Text(cond), note: String::new(), end: 0, line: Some(i) });
            continue;
        }
        // 赋值（`\201 = 8 * \101`、`$814 = 28`、`x += 1`）显示成 set；其他行的第一个词是命令或对象。
        let assign = rest.split_whitespace().next().is_some_and(|op| op.ends_with('=') && !op.starts_with("=="));
        let n = nodes.len();
        let node = if assign { leaf("set".into(), (i + 1).to_string(), t.to_owned()) } else { leaf(first.to_owned(), (i + 1).to_string(), rest.to_owned()) };
        nodes.push(Node { end: n + 1, ..node });
    }
    while let Some(at) = open.pop() {
        close(&mut nodes, at);
    }
    Tree { has_note: true, nodes }
}
