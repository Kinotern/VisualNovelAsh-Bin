//! SET：立绘配置树（`config.int/CharList.set`）。没有签名，整个文件是一串同级节点。
//!
//! ```text
//! 节点：
//!   u32 下一同级节点的相对偏移（0 = 本级最后一个，延伸到父节点末尾）
//!   u32 第一个子节点的相对偏移（0 = 没有子节点）
//!   u32 数据长度 n
//!   数据[n]：u32 编号 + 内容
//!   （数据与子节点之间若有空隙，原样保留为 padding）
//!   子节点…
//! ```
//! 典型 `CharList.set` 有四层：角色编号 → 立绘文件（编号 + 文件名[32]）→ 姿势编号 →
//! 表情（编号 + 名字[32] + 组[8] + 帧[32]）。第二层长 32 字节的写成文件名，第四层长 72 字节的写成名字 / 组 / 帧
//! （只是写法，回编时字节照样还原），其他写十六进制。定长字段在 NUL 之后若还有非零字节，另存一份 `字段_raw`。

use std::fmt::Write as _;

use anyhow::{Context, Result, bail, ensure};
use toml::{Table, Value};

use crate::io::{Reader, Writer, hex, unhex};
use crate::text::{self, Codepage};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Node {
    pub data: Vec<u8>,
    pub padding: Vec<u8>,
    pub children: Vec<Node>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Set {
    pub nodes: Vec<Node>,
}

/// 层级（从 1 数）和内容长度（不含编号）匹配的定长字符串字段：(名字, 长度)。
fn fields(level: usize, len: usize) -> &'static [(&'static str, usize)] {
    match (level, len) {
        (2, 32) => &[("file", 32)],
        (4, 72) => &[("name", 32), ("group", 8), ("frame", 32)],
        _ => &[],
    }
}

const MAX_DEPTH: usize = 32;

fn parse_list(bytes: &[u8], mut at: usize, end: usize, depth: usize) -> Result<Vec<Node>> {
    ensure!(depth <= MAX_DEPTH, "{}", trf!("嵌套超过 {MAX_DEPTH} 层", "nested deeper than {MAX_DEPTH} levels"));
    let mut out = Vec::new();
    while at < end {
        let mut r = Reader::new(&bytes[at..end]);
        let (next, child, size) = (r.u32()? as usize, r.u32()? as usize, r.u32()? as usize);
        let len = if next == 0 { end - at } else { next };
        let bad = || trf!("0x{at:X} 处的节点越界", "node at 0x{at:X} is out of bounds");
        ensure!(len >= 12 + size && len <= end - at, "{}", bad());
        let data_end = 12 + size;
        let pad_end = if child == 0 { len } else { child };
        ensure!(pad_end >= data_end && pad_end <= len, "{}", bad());
        out.push(Node {
            data: bytes[at + 12..at + data_end].to_vec(),
            padding: bytes[at + data_end..at + pad_end].to_vec(),
            children: if child == 0 { Vec::new() } else { parse_list(bytes, at + child, at + len, depth + 1)? },
        });
        at += len;
    }
    Ok(out)
}

fn write_list(w: &mut Writer, nodes: &[Node]) -> Result<()> {
    for (i, n) in nodes.iter().enumerate() {
        let mut sub = Writer::new();
        write_list(&mut sub, &n.children)?;
        let head = 12 + n.data.len() + n.padding.len();
        let len = head + sub.len();
        w.len_u32(if i + 1 == nodes.len() { 0 } else { len }, tr!("节点长度", "node length"))?;
        w.len_u32(if n.children.is_empty() { 0 } else { head }, tr!("子节点偏移", "child offset"))?;
        w.len_u32(n.data.len(), tr!("数据长度", "data length"))?;
        w.bytes(&n.data);
        w.bytes(&n.padding);
        w.bytes(&sub.finish());
    }
    Ok(())
}

impl Set {
    pub fn parse(bytes: &[u8]) -> Result<Self> {
        let set = Self { nodes: parse_list(bytes, 0, bytes.len(), 0)? };
        // 最后一个同级节点的“下一节点”必须是 0，否则重建出的字节不同。
        ensure!(set.build()? == bytes, "{}", tr!("SET 的节点链接不是标准写法，暂不支持", "the SET node links are not in the standard form; not supported yet"));
        Ok(set)
    }

    /// 供 `auto` 编码探测用的原始字符串切片（各层定长字符串字段 NUL 之前的字节）。
    pub fn raw_strings(&self) -> Vec<&[u8]> {
        fn walk<'a>(nodes: &'a [Node], level: usize, out: &mut Vec<&'a [u8]>) {
            for n in nodes {
                if n.data.len() >= 4 {
                    let body = &n.data[4..];
                    let mut at = 0;
                    for &(_, width) in fields(level, body.len()) {
                        let raw = &body[at..at + width];
                        let s = raw.split(|&b| b == 0).next().unwrap_or(raw);
                        if !s.is_empty() {
                            out.push(s);
                        }
                        at += width;
                    }
                }
                walk(&n.children, level + 1, out);
            }
        }
        let mut out = Vec::new();
        walk(&self.nodes, 1, &mut out);
        out
    }

    pub fn build(&self) -> Result<Vec<u8>> {
        let mut w = Writer::new();
        write_list(&mut w, &self.nodes)?;
        Ok(w.finish())
    }

    pub fn to_toml(&self, source: &str, cp: Codepage) -> String {
        let mut out = String::new();
        let _ = writeln!(out, "{}", trf!("#! {source} —— SET 立绘配置树（vnab 导出）", "#! {source} — SET sprite configuration tree (exported by vnab)"));
        let _ = writeln!(
            out,
            "{}",
            tr!(
                "#! 每个 [[node]] 是一个节点，子节点写在 [[node.node]] 里（缩进只为好读）。id 是编号；file / name / group / frame 是定长字段，\n#! 改了就按新文字写回（*_raw 是原字段的全部字节，文字没改时照它写回）；data 是无法识别的数据（十六进制）。\n",
                "#! Each [[node]] is a node; its children are [[node.node]] (indentation is only for reading). id is the number; file / name / group / frame are\n#! fixed-width fields written back from the text when changed (*_raw holds the original field bytes, used while the text is unchanged); data is unrecognized data (hex).\n"
            )
        );
        let _ = writeln!(out, "[file]\nkind = \"set\"  # {}", tr!("文件种类", "file kind"));
        let _ = writeln!(out, "encoding = \"{}\"  # {}", cp.name(), tr!("字符串的编码", "encoding of strings"));
        write_nodes(&mut out, &self.nodes, "node", cp);
        out
    }

    pub fn from_toml(src: &str) -> Result<Self> {
        let doc: Table = toml::from_str(src).context(tr!("TOML 语法错误", "TOML syntax error"))?;
        let name = doc
            .get("file")
            .and_then(|f| f.get("encoding"))
            .and_then(Value::as_str)
            .context(tr!("[file] 缺少 encoding（重新导出）", "[file] has no encoding (export again)"))?;
        let list = doc.get("node").context(tr!("没有 [[node]]", "no [[node]]"))?;
        Ok(Self { nodes: read_nodes(Some(list), "node", Codepage::parse(name)?)? })
    }
}

fn quote(s: &str) -> String {
    Value::String(s.to_owned()).to_string()
}

fn write_nodes(out: &mut String, nodes: &[Node], path: &str, cp: Codepage) {
    let pad = "  ".repeat(path.matches('.').count());
    for n in nodes {
        let _ = writeln!(out, "\n{pad}[[{path}]]");
        let rest = match n.data.first_chunk::<4>() {
            Some(id) => {
                let _ = writeln!(out, "{pad}id = {}", u32::from_le_bytes(*id));
                &n.data[4..]
            }
            None => &n.data[..],
        };
        let fs = fields(path.matches('.').count() + 1, rest.len());
        let mut at = 0;
        for &(key, len) in fs {
            let field = &rest[at..at + len];
            at += len;
            let end = field.iter().position(|&b| b == 0).unwrap_or(len);
            let _ = writeln!(out, "{pad}{key} = {}", quote(&text::decode(&field[..end], cp)));
            if field[end..].iter().any(|&b| b != 0) {
                let _ = writeln!(out, "{pad}{key}_raw = \"{}\"", hex(field));
            }
        }
        if fs.is_empty() && !rest.is_empty() {
            let _ = writeln!(out, "{pad}data = \"{}\"", hex(rest));
        }
        if !n.padding.is_empty() {
            let _ = writeln!(out, "{pad}padding = \"{}\"", hex(&n.padding));
        }
        write_nodes(out, &n.children, &format!("{path}.node"), cp);
    }
}

fn read_nodes(v: Option<&Value>, path: &str, cp: Codepage) -> Result<Vec<Node>> {
    let Some(v) = v else { return Ok(Vec::new()) };
    let list = v.as_array().with_context(|| trf!("{path} 应为节点数组", "{path} should be an array of nodes"))?;
    list.iter()
        .enumerate()
        .map(|(i, v)| {
            let at = format!("{path}[{i}]");
            let t = v.as_table().with_context(|| trf!("{at} 应为表", "{at} should be a table"))?;
            read_node(t, &at, cp).with_context(|| at.clone())
        })
        .collect()
}

fn read_node(t: &Table, path: &str, cp: Codepage) -> Result<Node> {
    for key in t.keys() {
        let known = matches!(key.as_str(), "id" | "data" | "padding" | "node" | "file" | "name" | "group" | "frame") || key.ends_with("_raw");
        ensure!(known, "{}", trf!("未知键 {key}", "unknown key {key}"));
    }
    let hex_of = |key: &str| -> Result<Vec<u8>> {
        match t.get(key) {
            None => Ok(Vec::new()),
            Some(v) => unhex(v.as_str().with_context(|| trf!("{key} 应为十六进制字符串", "{key} should be a hex string"))?),
        }
    };
    let mut data = Vec::new();
    if let Some(id) = t.get("id") {
        let id = id.as_integer().and_then(|i| u32::try_from(i).ok()).context(tr!("id 应为 0–4294967295 的整数", "id should be an integer in 0–4294967295"))?;
        data.extend(id.to_le_bytes());
    }
    match [("name", 4, 72), ("file", 2, 32)].into_iter().find(|(k, ..)| t.contains_key(*k)) {
        Some((_, level, len)) => {
            for &(key, width) in fields(level, len) {
                let s = t.get(key).and_then(Value::as_str).with_context(|| trf!("缺少字符串 {key}", "missing string {key}"))?;
                let new = text::to_bytes(s, cp)?;
                let raw = hex_of(&format!("{key}_raw"))?;
                // 文字没改：照原字节写回（保留 NUL 之后的内容）。
                if raw.len() == width && raw.split(|&b| b == 0).next() == Some(&new[..]) {
                    data.extend(raw);
                    continue;
                }
                ensure!(
                    new.len() < width,
                    "{}",
                    tr!(
                        format!("{key} 编码后 {} 字节，最多放 {} 字节", new.len(), width - 1),
                        format!("{key} is {} {} when encoded; at most {} fit", new.len(), vnab_core::log::noun(new.len(), "bytes"), width - 1)
                    )
                );
                let n = new.len();
                data.extend(new);
                data.resize(data.len() + width - n, 0);
            }
            if t.contains_key("data") {
                bail!("{}", tr!("有字符串字段时不能再写 data", "data cannot be combined with string fields"));
            }
        }
        None => data.extend(hex_of("data")?),
    }
    Ok(Node { data, padding: hex_of("padding")?, children: read_nodes(t.get("node"), &format!("{path}.node"), cp)? })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Set {
        let leaf = |id: u32, rest: &[u8]| Node { data: [&id.to_le_bytes()[..], rest].concat(), padding: Vec::new(), children: Vec::new() };
        let mut file = [0u8; 32];
        file[..12].copy_from_slice(b"ch01.set\0t\0t");
        let mut expr = [0u8; 72];
        expr[..4].copy_from_slice(b"\x8f\xce\x82\xa4");
        expr[32..36].copy_from_slice(b"cs03");
        expr[40..44].copy_from_slice(b"@16c");
        let mut pose = leaf(1, &[]);
        pose.children = vec![leaf(7, &expr), Node { padding: vec![0xAA], ..leaf(8, &[1, 2, 3]) }];
        let mut f = leaf(5, &file);
        f.children = vec![pose];
        let mut root = leaf(14, &[]);
        root.children = vec![f];
        Set { nodes: vec![root, leaf(15, &[])] }
    }

    #[test]
    fn round_trip() {
        let s = sample();
        let bytes = s.build().unwrap();
        assert_eq!(Set::parse(&bytes).unwrap(), s);
        let text = s.to_toml("t.set", Codepage::Cp932);
        assert!(
            text.contains("file = \"ch01.set\"") && text.contains("file_raw = ") && text.contains("name = \"笑う\"") && text.contains("data = \"010203\""),
            "{text}"
        );
        assert_eq!(Set::from_toml(&text).unwrap().build().unwrap(), bytes);
        assert!(Set::from_toml(&text.replace("encoding = ", "x = ")).is_err());
        assert!(Set::from_toml("[file]\nencoding = \"cp932\"\n").is_err());
        // 改文件名、加一个子节点。
        let edited = text
            .replace("file = \"ch01.set\"", "file = \"ch99.set\"")
            .replace("    [[node.node.node]]\n    id = 1\n", "    [[node.node.node]]\n    id = 1\n\n      [[node.node.node.node]]\n      id = 9\n");
        let e = Set::parse(&Set::from_toml(&edited).unwrap().build().unwrap()).unwrap();
        let f = &e.nodes[0].children[0];
        assert_eq!(&f.data[4..14], b"ch99.set\0\0");
        assert_eq!(f.children[0].children.len(), 3);
        assert_eq!(f.children[0].children[0].data, 9u32.to_le_bytes());
    }

    /// 实际样本测试（不在默认测试里跑）。
    #[test]
    #[ignore = "需要样本游戏（VNAB_CS_SAMPLES）"]
    fn real_samples() {
        let bytes = crate::samples::member("config.int", "CharList.set");
        let s = Set::parse(&bytes).unwrap();
        assert_eq!(s.build().unwrap(), bytes);
        let text = s.to_toml("CharList.set", Codepage::Cp932);
        assert_eq!(Set::from_toml(&text).unwrap().build().unwrap(), bytes);
        fn count(n: &[Node]) -> usize {
            n.iter().map(|n| 1 + count(&n.children)).sum()
        }
        println!("{} nodes\n{}", count(&s.nodes), text.lines().take(30).collect::<Vec<_>>().join("\n"));
    }
}
