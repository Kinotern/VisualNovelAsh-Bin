//! 可读的 TOML 输出。
//!
//! `toml` 自带的序列化会把对象数组展开成大量 `[[x]]` 段落。这里改为：放得下一行的值写成一行，
//! 放不下的数组每项一行，长数组在行尾标注序号（脚本里的编号就是这个序号），便于对照查找。
//! 多行内联表使用 TOML 1.1 语法。

use anyhow::{Context, Result};
use serde::Serialize;
use toml::{Table, Value};

const WIDTH: usize = 150;

/// 把可序列化的数据写成 TOML 文本；`comment` 逐行加 `#! ` 放在开头（标明由工具生成的说明注释）。
pub fn to_string(value: &impl Serialize, comment: &str) -> Result<String> {
    let value = Value::try_from(value).context(vnab_core::tr!("数据无法表示为 TOML", "data cannot be represented as TOML"))?;
    let Value::Table(table) = value else { anyhow::bail!("{}", vnab_core::tr!("顶层必须是表", "top level must be a table")) };
    let mut out = String::new();
    for line in comment.lines() {
        out.push_str(if line.is_empty() { "#!" } else { "#! " });
        out.push_str(line);
        out.push('\n');
    }
    if !comment.is_empty() {
        out.push('\n');
    }
    section(&mut out, &table, "");
    Ok(out)
}

fn is_table(v: &Value) -> bool {
    matches!(v, Value::Table(_))
}

fn section(out: &mut String, table: &Table, path: &str) {
    for (k, v) in table.iter().filter(|(_, v)| !is_table(v)) {
        let key = key(k);
        out.push_str(&key);
        out.push_str(" = ");
        out.push_str(&pretty(v, key.len() + 3, 0));
        out.push('\n');
    }
    for (k, v) in table {
        if let Value::Table(sub) = v {
            let path = if path.is_empty() { key(k) } else { format!("{path}.{}", key(k)) };
            out.push_str(&format!("\n[{path}]\n"));
            section(out, sub, &path);
        }
    }
}

fn key(k: &str) -> String {
    if !k.is_empty() && k.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-') { k.to_owned() } else { Value::String(k.to_owned()).to_string() }
}

/// 尝试在最多 `budget` 个字符内把 `v` 写成单行；超出预算立即中止，消除对大子树反复整棵展开的 O(N·Depth) 分配。
fn inline_within(v: &Value, budget: usize) -> Option<String> {
    fn push_str(out: &mut String, used: &mut usize, budget: usize, s: &str) -> bool {
        for c in s.chars() {
            *used += 1;
            if *used > budget {
                return false;
            }
            out.push(c);
        }
        true
    }
    fn go(v: &Value, out: &mut String, used: &mut usize, budget: usize) -> bool {
        match v {
            Value::Array(items) => {
                if !push_str(out, used, budget, "[") {
                    return false;
                }
                for (i, item) in items.iter().enumerate() {
                    if i > 0 && !push_str(out, used, budget, ", ") {
                        return false;
                    }
                    if !go(item, out, used, budget) {
                        return false;
                    }
                }
                push_str(out, used, budget, "]")
            }
            Value::Table(t) if t.is_empty() => push_str(out, used, budget, "{}"),
            Value::Table(t) => {
                if !push_str(out, used, budget, "{ ") {
                    return false;
                }
                for (i, (k, val)) in t.iter().enumerate() {
                    if i > 0 && !push_str(out, used, budget, ", ") {
                        return false;
                    }
                    if !push_str(out, used, budget, &key(k)) || !push_str(out, used, budget, " = ") || !go(val, out, used, budget) {
                        return false;
                    }
                }
                push_str(out, used, budget, " }")
            }
            other => push_str(out, used, budget, &other.to_string()),
        }
    }
    let mut out = String::new();
    let mut used = 0;
    go(v, &mut out, &mut used, budget).then_some(out)
}

/// `column` 是当前行已占的宽度，`indent` 是多行展开时的缩进。
fn pretty(v: &Value, column: usize, indent: usize) -> String {
    if let Some(budget) = WIDTH.checked_sub(column)
        && let Some(flat) = inline_within(v, budget)
    {
        return flat;
    }
    let pad = " ".repeat(indent + 2);
    match v {
        Value::Array(items) => {
            let numbered = items.len() > 4 && items.iter().any(|i| matches!(i, Value::Table(_) | Value::Array(_) | Value::String(_)));
            let mut s = String::from("[\n");
            for (n, item) in items.iter().enumerate() {
                s.push_str(&pad);
                s.push_str(&pretty(item, indent + 2, indent + 2));
                s.push(',');
                if numbered {
                    s.push_str(&format!("  # {n}"));
                }
                s.push('\n');
            }
            s.push_str(&" ".repeat(indent));
            s.push(']');
            s
        }
        Value::Table(t) => {
            let mut s = String::from("{\n");
            for (k, item) in t {
                let key = key(k);
                s.push_str(&format!("{pad}{key} = {},\n", pretty(item, indent + 2 + key.len() + 3, indent + 2)));
            }
            s.push_str(&" ".repeat(indent));
            s.push('}');
            s
        }
        other => other.to_string(),
    }
}

#[cfg(test)]
mod tests {
    #[derive(serde::Serialize, serde::Deserialize, PartialEq, Debug)]
    struct Doc {
        name: String,
        list: Vec<Item>,
    }
    #[derive(serde::Serialize, serde::Deserialize, PartialEq, Debug)]
    struct Item {
        a: String,
        b: Vec<u32>,
    }

    #[test]
    fn round_trip() {
        let doc = Doc { name: "x\"y".into(), list: (0usize..40).map(|i| Item { a: format!("名字{i}").repeat(i % 7 + 1), b: vec![i as u32; i] }).collect() };
        let text = super::to_string(&doc, "测试").unwrap();
        assert_eq!(toml::from_str::<Doc>(&text).unwrap(), doc);
    }

    #[test]
    fn inline_within_honors_budget() {
        let v = toml::Value::Array((0..20).map(toml::Value::Integer).collect());
        assert!(super::inline_within(&v, 10).is_none());
        let small = toml::Value::Array(vec![toml::Value::Integer(1), toml::Value::Integer(2)]);
        assert_eq!(super::inline_within(&small, 10).as_deref(), Some("[1, 2]"));
        assert!(super::inline_within(&small, 5).is_none());
    }
}
