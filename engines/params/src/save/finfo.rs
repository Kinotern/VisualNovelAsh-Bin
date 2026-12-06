//! `finfo.ini`：封包目录缓存（Start.exe 489060 写，486780 读）。
//!
//! ```text
//! u32 文件节点总数
//! 重复到文件尾：
//!   u8 n, 封包名[n]   i64 修改时间（Unix 秒）   u64 封包大小   u32 LINK 版本   u32 文件节点数   u32 树字节数   树
//! 树节点：文件 u8 1, u16 n, 名字[n], u64 偏移, u32 长度, u16 flags
//!         目录 u8 0, u16 n, 名字[n], u32 子节点数, 子节点…
//! ```
//! 早期作品（BB 01～13）是另一种布局：没有目录树，文件表是扁平的。
//! ```text
//!   u8 n, 封包名[n]   u8 m, 短名[m]   u32 文件表字节数   u32 文件数   i64 修改时间   u32 封包大小   u32 LINK 版本   文件表
//! 文件：u16 n, 名字[n], u32 偏移, u32 长度, u16 flags
//! ```
//! 文件里没有版本号，params.dat、脚本的版本也分不出来（BB13、14 都是 v05.7 / Ver5.3，布局不同）；布局由主程序决定，
//! 看主程序里的类型信息（见 [`crate::vars::finfo_layout`]）。对不上布局的文件报错。
//! 缓存与封包的时间、大小对不上时游戏会重建它，所以一般不用改；导出主要用于查看。

use std::fmt::Write as _;

use anyhow::{Context, Result, bail};

use super::{Doc, check_table_keys, encode_str, int, quote, show, u64 as read_u64, utc};
use crate::io::{Reader, Writer};
use crate::text::Codepage;
use crate::vars::FinfoLayout;
use vnab_core::log::noun;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Node {
    File { name: Vec<u8>, offset: u64, length: u32, flags: u16 },
    Dir { name: Vec<u8>, children: Vec<Node> },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Archive {
    pub name: Vec<u8>,
    /// 早期布局才有的短名（`bgd.arc` → `bgd`）。
    pub short: Option<Vec<u8>>,
    pub time: i64,
    pub size: u64,
    pub version: u32,
    pub count: u32,
    pub nodes: Vec<Node>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Finfo {
    pub layout: FinfoLayout,
    pub total: u32,
    pub archives: Vec<Archive>,
}

/// 目录嵌套上限：损坏的文件可能无限嵌套，超过就报错。
const MAX_DEPTH: usize = 64;

fn node(r: &mut Reader<'_>, depth: usize) -> Result<Node> {
    if depth > MAX_DEPTH {
        bail!("{}", trf!("目录树嵌套超过 {MAX_DEPTH} 层", "directory tree is nested deeper than {MAX_DEPTH} levels"));
    }
    let kind = r.u8()?;
    let n = usize::from(r.u16()?);
    let name = r.take(n)?.to_vec();
    Ok(match kind {
        1 => Node::File { name, offset: read_u64(r)?, length: r.u32()?, flags: r.u16()? },
        0 => {
            let c = r.u32()? as usize;
            let mut children = Vec::with_capacity(c.min(r.remaining()));
            for _ in 0..c {
                children.push(node(r, depth + 1)?);
            }
            Node::Dir { name, children }
        }
        k => bail!("{}", trf!("未知的树节点类型 {k}", "unknown tree node type {k}")),
    })
}

fn name_len(w: &mut Writer, name: &[u8]) -> Result<()> {
    w.len_u16(name.len(), tr!("名字字节数", "name byte count"))?;
    w.bytes(name);
    Ok(())
}

fn write_node(w: &mut Writer, n: &Node) -> Result<()> {
    match n {
        Node::File { name, offset, length, flags } => {
            w.u8(1);
            name_len(w, name)?;
            w.bytes(&offset.to_le_bytes());
            w.u32(*length);
            w.u16(*flags);
        }
        Node::Dir { name, children } => {
            w.u8(0);
            name_len(w, name)?;
            w.len_u32(children.len(), tr!("子节点数", "child count"))?;
            children.iter().try_for_each(|c| write_node(w, c))?;
        }
    }
    Ok(())
}

fn parse_tree(bytes: &[u8]) -> Result<Vec<Node>> {
    let mut r = Reader::new(bytes);
    let mut nodes = Vec::new();
    while !r.is_end() {
        nodes.push(node(&mut r, 0)?);
    }
    Ok(nodes)
}

fn tree_bytes(nodes: &[Node]) -> Result<Vec<u8>> {
    let mut w = Writer::new();
    nodes.iter().try_for_each(|n| write_node(&mut w, n))?;
    Ok(w.finish())
}

/// 早期布局的扁平文件表。
fn parse_flat(bytes: &[u8], count: u32) -> Result<Vec<Node>> {
    let mut r = Reader::new(bytes);
    let mut nodes = Vec::new();
    for _ in 0..count {
        let n = usize::from(r.u16()?);
        let name = r.take(n)?.to_vec();
        nodes.push(Node::File { name, offset: u64::from(r.u32()?), length: r.u32()?, flags: r.u16()? });
    }
    if !r.is_end() {
        let left = r.remaining();
        bail!("{}", tr!(format!("文件表末尾多出 {left} 字节"), format!("{left} {} after the file table", noun(left, "extra bytes"))));
    }
    Ok(nodes)
}

fn flat_bytes(nodes: &[Node]) -> Result<Vec<u8>> {
    let mut w = Writer::new();
    for n in nodes {
        let Node::File { name, offset, length, flags } = n else {
            bail!("{}", tr!("早期布局的 finfo.ini 没有目录节点", "the early finfo.ini layout has no directory nodes"));
        };
        name_len(&mut w, name)?;
        w.u32(u32::try_from(*offset).context(tr!("早期布局的偏移超出 u32", "offset exceeds u32 in the early layout"))?);
        w.u32(*length);
        w.u16(*flags);
    }
    Ok(w.finish())
}

impl Finfo {
    /// 按 `layout` 读；不匹配就报错（带是第几个封包）。
    pub fn parse(bytes: &[u8], layout: FinfoLayout) -> Result<Self> {
        let mut r = Reader::new(bytes);
        let total = r.u32().context(tr!("finfo.ini 太短", "finfo.ini is too short"))?;
        let mut archives = Vec::new();
        while !r.is_end() {
            let (at, i) = (r.pos(), archives.len() + 1);
            let a = match layout {
                FinfoLayout::Flat => Self::flat_archive(&mut r),
                FinfoLayout::Tree => Self::tree_archive(&mut r),
            };
            archives.push(a.with_context(|| trf!("第 {i} 个封包（0x{at:X}）解析失败", "failed to parse archive #{i} (0x{at:X})"))?);
        }
        let f = Self { layout, total, archives };
        if f.build()? != bytes {
            bail!("{}", tr!("finfo.ini 编不回原样", "finfo.ini does not encode back to the original"));
        }
        Ok(f)
    }

    fn flat_archive(r: &mut Reader<'_>) -> Result<Archive> {
        let n = usize::from(r.u8()?);
        let name = r.take(n)?.to_vec();
        let m = usize::from(r.u8()?);
        let short = Some(r.take(m)?.to_vec());
        let len = r.u32()? as usize;
        let count = r.u32()?;
        let time = read_u64(r)? as i64;
        let size = u64::from(r.u32()?);
        let version = r.u32()?;
        Ok(Archive { name, short, time, size, version, count, nodes: parse_flat(r.take(len)?, count)? })
    }

    fn tree_archive(r: &mut Reader<'_>) -> Result<Archive> {
        let n = usize::from(r.u8()?);
        let name = r.take(n)?.to_vec();
        let time = read_u64(r)? as i64;
        let size = read_u64(r)?;
        let version = r.u32()?;
        let count = r.u32()?;
        let len = r.u32()? as usize;
        Ok(Archive { name, short: None, time, size, version, count, nodes: parse_tree(r.take(len)?)? })
    }

    pub fn build(&self) -> Result<Vec<u8>> {
        let mut w = Writer::new();
        w.u32(self.total);
        for a in &self.archives {
            w.len_u8(a.name.len(), tr!("封包名字节数", "archive name byte count"))?;
            w.bytes(&a.name);
            match (self.layout, &a.short) {
                (FinfoLayout::Flat, Some(short)) => {
                    let table = flat_bytes(&a.nodes)?;
                    w.len_u8(short.len(), tr!("短名字节数", "short name byte count"))?;
                    w.bytes(short);
                    w.len_u32(table.len(), tr!("文件表字节数", "file table byte count"))?;
                    w.u32(a.count);
                    w.bytes(&a.time.to_le_bytes());
                    w.u32(u32::try_from(a.size).context(tr!("早期布局的封包大小超出 u32", "archive size exceeds u32 in the early layout"))?);
                    w.u32(a.version);
                    w.bytes(&table);
                }
                (FinfoLayout::Tree, None) => {
                    w.bytes(&a.time.to_le_bytes());
                    w.bytes(&a.size.to_le_bytes());
                    w.u32(a.version);
                    w.u32(a.count);
                    let tree = tree_bytes(&a.nodes)?;
                    w.len_u32(tree.len(), tr!("树字节数", "tree byte count"))?;
                    w.bytes(&tree);
                }
                (FinfoLayout::Flat, None) => bail!("{}", tr!("flat 布局的封包要有 short", "archives of the flat layout need short")),
                (FinfoLayout::Tree, Some(_)) => bail!("{}", tr!("tree 布局的封包没有 short", "archives of the tree layout have no short")),
            }
        }
        Ok(w.finish())
    }

    pub fn to_toml(&self, source: &str, cp: Codepage) -> String {
        let mut out = String::new();
        let _ = writeln!(out, "{}", trf!("#! {source} —— 封包目录缓存（vnab 导出）", "#! {source} — archive directory cache (exported by vnab)"));
        let _ = writeln!(
            out,
            "{}",
            tr!(
                "#! 游戏启动时按封包的修改时间和大小判断缓存是否有效，不匹配就自己重建；一般只需查看，不必修改。\n",
                "#! At startup the game checks the cache against each archive's modification time and size and rebuilds it on mismatch; usually you only need to view it, not edit it.\n"
            )
        );
        let _ = writeln!(out, "[file]\nkind = \"finfo\"  # {}", tr!("文件种类，回写时据此识别", "file kind, used to identify it on write-back"));
        let layout = match self.layout {
            FinfoLayout::Flat => "flat",
            FinfoLayout::Tree => "tree",
        };
        let _ = writeln!(
            out,
            "layout = \"{layout}\"  # {}",
            tr!("flat = 扁平文件表，tree = 目录树（由主程序决定）", "flat = flat file table, tree = directory tree (decided by the main program)")
        );
        let _ = writeln!(out, "total = {}  # {}", self.total, tr!("所有封包的文件节点总数", "total file nodes across all archives"));
        let _ = writeln!(out, "encoding = \"{}\"  # {}", cp.name(), tr!("名字的编码", "encoding of names"));
        for a in &self.archives {
            let _ = writeln!(out, "\n[[archive]]");
            let _ = writeln!(out, "name = {}", quote(&show(&a.name, cp)));
            if let Some(short) = &a.short {
                let _ = writeln!(out, "short = {}  # {}", quote(&show(short, cp)), tr!("早期布局才有的短名", "short name, only in the early layout"));
            }
            let _ = writeln!(out, "time = {}  # {}", a.time, utc(a.time));
            let _ = writeln!(out, "size = {}  # {}", a.size as i64, tr!("封包字节数", "archive size in bytes"));
            let _ = writeln!(out, "version = {}  # {}", a.version, tr!("LINK 版本", "LINK version"));
            let _ = writeln!(out, "count = {}  # {}", a.count, tr!("文件节点数", "file node count"));
            let _ = writeln!(out, "files = [");
            write_nodes(&mut out, &a.nodes, cp, 1);
            let _ = writeln!(out, "]");
        }
        out
    }

    pub fn from_toml(text: &str) -> Result<Self> {
        Self::from_toml_with(text, None)
    }

    pub fn from_toml_with(text: &str, forced: Option<Codepage>) -> Result<Self> {
        let doc = Doc::parse(text)?;
        doc.check_sections(&["file", "archive"])?;
        doc.check_keys("file", &["kind", "layout", "total", "encoding"])?;
        let from_cp = doc.opt_encoding("encoding")?;
        let cp = match forced.or(from_cp) {
            Some(c) => c,
            None => {
                bail!("{}", tr!("缺少 [file] encoding（用 --encoding 指定写入编码）", "missing [file] encoding (give the output encoding with --encoding)"))
            }
        };
        let layout = match doc.string("file", "layout")? {
            "flat" => FinfoLayout::Flat,
            "tree" => FinfoLayout::Tree,
            other => bail!("{}", trf!("未知的 [file] layout = \"{other}\"（仅支持 flat / tree）", "[file] layout = \"{other}\" is unknown (flat / tree)")),
        };
        let total: u32 = super::ranged(doc.int("file", "total")?, "[file] total")?;
        let mut archives = Vec::new();
        // 没有封包的缓存 total 是 0；不是 0 而没有 [[archive]] 就是删掉了。
        let list = match doc.root.get("archive") {
            Some(v) => v.as_array().map(Vec::as_slice).context(tr!("archive 应为 [[archive]]", "archive should be [[archive]]"))?,
            None if total == 0 => &[],
            None => bail!("{}", tr!("缺少 [[archive]]", "missing [[archive]]")),
        };
        let allowed_arc: &[&str] = match layout {
            FinfoLayout::Flat => &["name", "short", "time", "size", "version", "count", "files"],
            FinfoLayout::Tree => &["name", "time", "size", "version", "count", "files"],
        };
        for (i, item) in list.iter().enumerate() {
            let n = i + 1;
            let at = trf!("第 {n} 个 [[archive]]", "[[archive]] #{n}");
            let a = item.as_table().with_context(|| trf!("{at} 应为表", "{at} should be a table"))?;
            check_table_keys(a, allowed_arc, &at)?;
            let get = |k: &str| a.get(k).with_context(|| trf!("{at} 缺少 {k}", "{at} is missing {k}"));
            let name_s = get("name")?.as_str().with_context(|| trf!("{at} name 应为字符串", "{at} name should be a string"))?;
            let name = encode_str(name_s, from_cp, cp, false, &format!("{at} name"))?;
            let nodes = read_nodes(get("files")?, from_cp, cp, &at)?;
            let short = match a.get("short") {
                Some(s) => {
                    let s = s.as_str().with_context(|| trf!("{at} short 应为字符串", "{at} short should be a string"))?;
                    Some(encode_str(s, from_cp, cp, false, &format!("{at} short"))?)
                }
                None => None,
            };
            archives.push(Archive {
                name,
                short,
                time: int(get("time")?, &format!("{at} time"))?,
                size: super::ranged(int(get("size")?, &format!("{at} size"))?, &format!("{at} size"))?,
                version: super::ranged(int(get("version")?, &format!("{at} version"))?, &at)?,
                count: super::ranged(int(get("count")?, &format!("{at} count"))?, &at)?,
                nodes,
            });
        }
        Ok(Self { layout, total, archives })
    }
}

fn write_nodes(out: &mut String, nodes: &[Node], cp: Codepage, depth: usize) {
    let pad = "  ".repeat(depth);
    for n in nodes {
        match n {
            Node::File { name, offset, length, flags } => {
                let _ = writeln!(out, "{pad}{{ name = {}, offset = {}, length = {length}, flags = {flags} }},", quote(&show(name, cp)), *offset as i64);
            }
            Node::Dir { name, children } => {
                let _ = writeln!(out, "{pad}{{ dir = {}, children = [", quote(&show(name, cp)));
                write_nodes(out, children, cp, depth + 1);
                let _ = writeln!(out, "{pad}] }},");
            }
        }
    }
}

fn read_nodes(v: &toml::Value, from_cp: Option<Codepage>, cp: Codepage, at: &str) -> Result<Vec<Node>> {
    let list = v.as_array().with_context(|| trf!("{at} 的 files / children 应为数组", "{at} files / children should be an array"))?;
    list.iter()
        .map(|n| {
            let t = n.as_table().with_context(|| trf!("{at} 的节点应为表", "{at} nodes should be tables"))?;
            if let Some(dir) = t.get("dir") {
                check_table_keys(t, &["dir", "children"], at)?;
                let s = dir.as_str().with_context(|| trf!("{at} dir 应为字符串", "{at} dir should be a string"))?;
                let name = encode_str(s, from_cp, cp, false, &format!("{at} dir"))?;
                let children =
                    read_nodes(t.get("children").with_context(|| trf!("{at} 目录缺少 children", "{at} directory is missing children"))?, from_cp, cp, at)?;
                return Ok(Node::Dir { name, children });
            }
            check_table_keys(t, &["name", "offset", "length", "flags"], at)?;
            let get = |k: &str| t.get(k).with_context(|| trf!("{at} 的文件节点缺少 {k}", "{at} file node is missing {k}"));
            let s = get("name")?.as_str().with_context(|| trf!("{at} name 应为字符串", "{at} name should be a string"))?;
            Ok(Node::File {
                name: encode_str(s, from_cp, cp, false, &format!("{at} name"))?,
                offset: super::ranged(int(get("offset")?, &format!("{at} offset"))?, &format!("{at} offset"))?,
                length: super::ranged(int(get("length")?, at)?, at)?,
                flags: super::ranged(int(get("flags")?, at)?, at)?,
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tree() -> Finfo {
        Finfo {
            layout: FinfoLayout::Tree,
            total: 2,
            archives: vec![
                Archive {
                    name: b"bgd.arc".to_vec(),
                    short: None,
                    time: 1_700_000_000,
                    size: 1234,
                    version: 6,
                    count: 2,
                    nodes: vec![
                        Node::File { name: b"a.bmp".to_vec(), offset: 10, length: 20, flags: 2 },
                        Node::Dir { name: b"sub".to_vec(), children: vec![Node::File { name: b"b.bmp".to_vec(), offset: 30, length: 1, flags: 0 }] },
                    ],
                },
                Archive { name: b"x.arc".to_vec(), short: None, time: 0, size: 0, version: 6, count: 0, nodes: Vec::new() },
            ],
        }
    }

    fn flat() -> Finfo {
        Finfo {
            layout: FinfoLayout::Flat,
            total: 2,
            archives: vec![
                Archive {
                    name: b"bgd.arc".to_vec(),
                    short: Some(b"bgd".to_vec()),
                    time: 1_389_435_082,
                    size: 216_045_860,
                    version: 6,
                    count: 2,
                    nodes: vec![
                        Node::File { name: b"bg_black.bmp".to_vec(), offset: 0x32, length: 0x67, flags: 2 },
                        Node::File { name: b"a.alp".to_vec(), offset: 0x269, length: 0x25800C, flags: 0 },
                    ],
                },
                Archive { name: b"bgm.arc".to_vec(), short: Some(b"bgm".to_vec()), time: 0, size: 5, version: 6, count: 0, nodes: Vec::new() },
            ],
        }
    }

    /// 两种布局各自往返；按另一种布局读报错，不换着试。
    #[test]
    fn both_layouts() {
        for (f, other) in [(tree(), FinfoLayout::Flat), (flat(), FinfoLayout::Tree)] {
            let bytes = f.build().unwrap();
            assert_eq!(Finfo::parse(&bytes, f.layout).unwrap(), f);
            assert!(Finfo::parse(&bytes, other).is_err());
            assert!(Finfo::parse(&bytes[..bytes.len() - 1], f.layout).is_err());
            assert_eq!(Finfo::from_toml(&f.to_toml("finfo.ini", Codepage::Cp932)).unwrap(), f);
        }
        // 封包名后紧跟短名。
        assert_eq!(&flat().build().unwrap()[4..13], b"\x07bgd.arc\x03");
    }

    /// 名字太长报错，不让长度字段回绕；flat / tree 和 short 不匹配报错。
    #[test]
    fn lengths_are_checked() {
        let mut f = tree();
        f.archives[0].name = vec![b'a'; 256];
        assert!(f.build().is_err());
        let mut f = tree();
        f.archives[0].nodes = vec![Node::File { name: vec![b'a'; 65536], offset: 0, length: 0, flags: 0 }];
        assert!(f.build().is_err());
        let mut f = flat();
        f.archives[0].short = Some(vec![b'a'; 256]);
        assert!(f.build().is_err());
        f.archives[0].short = None;
        assert!(f.build().is_err());
        let mut f = tree();
        f.archives[0].short = Some(b"x".to_vec());
        assert!(f.build().is_err());
    }

    /// TOML 里缺 [[archive]]、layout、encoding 都报错。
    #[test]
    fn missing_parts() {
        let text = tree().to_toml("finfo.ini", Codepage::Gbk);
        assert!(text.contains("encoding = \"gbk\""));
        let cut = text.split("\n[[archive]]").next().unwrap();
        assert!(Finfo::from_toml(cut).is_err());
        for key in ["layout", "encoding", "total"] {
            let without: String = text.lines().filter(|l| !l.starts_with(&format!("{key} = "))).map(|l| format!("{l}\n")).collect();
            assert!(Finfo::from_toml(&without).is_err(), "{key}");
        }
    }

    #[test]
    fn deep_tree_is_an_error() {
        // 10 万层空目录：不能爆栈。
        let mut tree = Vec::new();
        for _ in 0..100_000 {
            tree.extend_from_slice(&[0, 0, 0, 1, 0, 0, 0]);
        }
        assert!(parse_tree(&tree).is_err());
    }

    #[test]
    fn rejects_unknown_keys_and_negative_offsets() {
        let text = flat().to_toml("finfo.ini", Codepage::Gbk);
        assert!(Finfo::from_toml(&format!("{text}\nextra_key = 1\n")).is_err());
        let neg = text.replacen("offset = 50", "offset = -1", 1);
        assert_ne!(neg, text);
        assert!(Finfo::from_toml(&neg).is_err());
    }
}
