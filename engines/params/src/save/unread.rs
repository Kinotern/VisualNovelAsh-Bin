//! `unread.ini`：已读标记（Start.exe 494280 读、43D4E7 写）。
//!
//! ```text
//! u32 n, u8[n]   message.dat 的 Commands（脚本 text 指令的 msg 号）
//! u32 n, u8[n]   选项（B 段）
//! u32 n, u8[n]   正文块（C 段）
//! ```
//! 每字节 0 / 1。导出时把已读的编号写成区间，便于看和改。
//! 早期作品（BB 01～11 的主程序）只有前两组，没有正文块这一组；BB 12 起三组都读，少一组就读失败。所以两组之后正好到文件尾的
//! 是两组的，后面还有内容的必须读得成第三组，读不成报错。

use std::fmt::Write as _;

use anyhow::{Context, Result, bail};

use super::{Doc, quote, ranged, tail_line};

/// 每组已读标记上限（防畸形 TOML 触发 OOM）。
const MAX_FLAGS: usize = 16 * 1024 * 1024;

/// (键, 中文说明, 英文说明)。
pub const GROUPS: [(&str, &str, &str); 3] = [
    ("format", "文本指令（message.dat Commands，脚本里 text 的 msg 号）", "text commands (message.dat Commands, the msg number of text in scripts)"),
    ("choice", "选项", "choices"),
    ("body", "正文块", "body blocks"),
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unread {
    pub groups: [Vec<u8>; 3],
    /// 文件里有没有第三组（正文块）。早期作品没有。
    pub has_body: bool,
    pub tail: Vec<u8>,
}

/// 编号集合 → `["0-15", "88"]`。
fn ranges(flags: &[u8]) -> Vec<String> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < flags.len() {
        if flags[i] != 1 {
            i += 1;
            continue;
        }
        let start = i;
        while i < flags.len() && flags[i] == 1 {
            i += 1;
        }
        out.push(if i - 1 == start { start.to_string() } else { format!("{start}-{}", i - 1) });
    }
    out
}

impl Unread {
    pub fn parse(bytes: &[u8]) -> Result<Self> {
        let mut at = 0;
        let mut groups: [Vec<u8>; 3] = Default::default();
        let mut has_body = true;
        for (k, (g, (name, _, _))) in groups.iter_mut().zip(GROUPS).enumerate() {
            if k == 2 && at == bytes.len() {
                has_body = false;
                break;
            }
            let n = bytes.get(at..at + 4).with_context(|| trf!("{name} 个数被截断", "{name} count is truncated"))?;
            let n = u32::from_le_bytes([n[0], n[1], n[2], n[3]]) as usize;
            *g = bytes
                .get(at + 4..at + 4 + n)
                .with_context(|| {
                    tr!(
                        format!("{name} 应有 {n} 个标记，文件不够长"),
                        format!("{name} should have {n} {}, but the file is too short", vnab_core::log::noun(n, "flags"))
                    )
                })?
                .to_vec();
            at += 4 + n;
        }
        Ok(Self { groups, has_body, tail: bytes[at..].to_vec() })
    }

    pub fn build(&self) -> Vec<u8> {
        let mut out = Vec::new();
        for g in &self.groups[..self.present()] {
            out.extend((g.len() as u32).to_le_bytes());
            out.extend(g);
        }
        out.extend(&self.tail);
        out
    }

    /// 文件里实际有几组。
    pub fn present(&self) -> usize {
        if self.has_body { 3 } else { 2 }
    }

    /// 每组 (已读, 总数)。
    pub fn counts(&self) -> [(usize, usize); 3] {
        self.groups.each_ref().map(|g| (g.iter().filter(|&&b| b == 1).count(), g.len()))
    }

    /// 全部标成已读。
    pub fn read_all(&mut self) {
        for g in &mut self.groups {
            g.fill(1);
        }
    }

    pub fn to_toml(&self, source: &str) -> String {
        let mut out = String::new();
        let _ = writeln!(
            out,
            "{}",
            trf!(
                "#! {source} —— 已读标记（vnab 导出，改完用 vnab params save import 写回）",
                "#! {source} — read flags (exported by vnab; write back with vnab params save import after editing)"
            )
        );
        let _ = writeln!(
            out,
            "{}",
            tr!(
                "#! [read] 里列出已读的编号，\"10-20\" 表示 10 到 20 都已读；没列出的就是未读。",
                "#! [read] lists the read numbers; \"10-20\" means 10 through 20 are all read; anything not listed is unread."
            )
        );
        let _ = writeln!(
            out,
            "{}",
            tr!(
                "#! 编号与 vnab params msg export 的 ◇ 行一致（format = Commands 下标，choice = B，body = C）。\n",
                "#! Numbers match the ◇ lines of vnab params msg export (format = Commands index, choice = B, body = C).\n"
            )
        );
        let _ = writeln!(out, "[file]\nkind = \"unread\"  # {}", tr!("文件种类，回写时据此识别", "file kind, used to identify it on write-back"));
        let _ = writeln!(
            out,
            "groups = {}  # {}",
            self.present(),
            tr!("文件里有几组（早期作品只有前两组）", "number of groups in the file (early titles have only the first two)")
        );
        for ((name, zh, en), (read, total)) in GROUPS.iter().zip(self.counts()).take(self.present()) {
            let _ = writeln!(out, "{name} = {total}  # {}", trf!("{zh}：已读 {read} / {total}", "{en}: {read} / {total} read"));
        }
        out.push_str(&tail_line(&self.tail));
        let _ = writeln!(out, "\n[read]");
        for ((name, _, _), g) in GROUPS.iter().zip(&self.groups).take(self.present()) {
            let list: Vec<String> = ranges(g).iter().map(|r| quote(r)).collect();
            let _ = writeln!(out, "{name} = [{}]", list.join(", "));
        }
        let mut other = String::new();
        for ((name, _, _), g) in GROUPS.iter().zip(&self.groups) {
            let odd: Vec<String> = g.iter().enumerate().filter(|(_, b)| **b > 1).map(|(i, b)| format!("\"{i}\" = {b}")).collect();
            if !odd.is_empty() {
                let _ = writeln!(other, "{name} = {{ {} }}", odd.join(", "));
            }
        }
        if !other.is_empty() {
            let _ = writeln!(
                out,
                "\n[other]  # {}\n{other}",
                tr!("既不是 0 也不是 1 的字节（不知道含义），原样保留", "bytes that are neither 0 nor 1 (meaning unknown), kept as is")
            );
        }
        out
    }

    pub fn from_toml(text: &str) -> Result<Self> {
        let doc = Doc::parse(text)?;
        doc.check_sections(&["file", "read", "other"])?;
        let mut groups: [Vec<u8>; 3] = Default::default();
        let has_body = match doc.int("file", "groups")? {
            2 => false,
            3 => true,
            n => bail!("{}", trf!("[file] groups = {n} 不对（2 或 3）", "[file] groups = {n} is invalid (2 or 3)")),
        };
        if !has_body && (doc.value("file", "body").is_ok() || doc.value("read", "body").is_ok()) {
            bail!("{}", tr!("[file] groups = 2，却写了 body", "[file] groups = 2, but body is given"));
        }
        doc.check_keys(
            "file",
            if has_body { &["kind", "groups", "format", "choice", "body", "tail"] } else { &["kind", "groups", "format", "choice", "tail"] },
        )?;
        let group_keys: &[&str] = if has_body { &["format", "choice", "body"] } else { &["format", "choice"] };
        doc.check_keys("read", group_keys)?;
        doc.check_keys("other", group_keys)?;
        for (g, (name, _, _)) in groups.iter_mut().zip(GROUPS).take(if has_body { 3 } else { 2 }) {
            let n: usize = ranged(doc.int("file", name)?, &format!("[file] {name}"))?;
            if n > MAX_FLAGS {
                bail!("{}", trf!("[file] {name} = {n} 超出上限（最多 {MAX_FLAGS}）", "[file] {name} = {n} exceeds limit (at most {MAX_FLAGS})"));
            }
            *g = vec![0; n];
            let list = doc.value("read", name)?.as_array().with_context(|| trf!("[read] {name} 应为数组", "[read] {name} should be an array"))?;
            for item in list {
                let s = item
                    .as_str()
                    .with_context(|| trf!("[read] {name} 的每项应为字符串，如 \"10-20\"", "[read] {name}: each item should be a string, e.g. \"10-20\""))?;
                let (a, b) = s.split_once('-').unwrap_or((s, s));
                let parse = |x: &str| {
                    x.trim().parse::<usize>().with_context(|| trf!("[read] {name} 里的“{s}”不是编号或区间", "[read] {name}: \"{s}\" is not a number or range"))
                };
                let (a, b) = (parse(a)?, parse(b)?);
                if a > b || b >= n {
                    let max = n.saturating_sub(1);
                    bail!("{}", trf!("[read] {name} 里的“{s}”超出 0～{max}", "[read] {name}: \"{s}\" is outside 0-{max}"));
                }
                g[a..=b].fill(1);
            }
            if let Some(odd) = doc.root.get("other").and_then(|o| o.get(name)) {
                let odd = odd.as_table().with_context(|| trf!("[other] {name} 应为表", "[other] {name} should be a table"))?;
                for (k, v) in odd {
                    let i: usize = k.parse().with_context(|| trf!("[other] {name} 的键“{k}”不是编号", "[other] {name}: key \"{k}\" is not a number"))?;
                    let at = format!("[other] {name} {k}");
                    let b: u8 = ranged(super::int(v, &at)?, &at)?;
                    *g.get_mut(i).with_context(|| trf!("{at} 超出范围", "{at} is out of range"))? = b;
                }
            }
        }
        Ok(Self { groups, has_body, tail: doc.tail()? })
    }
}

/// 计数与 message.dat 是否吻合（引擎只要有一组相同就沿用文件）。
pub fn check_counts(u: &Unread, expected: [usize; 3]) -> Option<String> {
    let got = u.groups.each_ref().map(Vec::len);
    let (e, g) = (expected, got);
    // 两组的老格式只比前两组。
    (got[..u.present()] != expected[..u.present()]).then(|| {
        trf!(
            "message.dat 里是 {} / {} / {}，文件里是 {} / {} / {}",
            "message.dat has {} / {} / {}, the file has {} / {} / {}",
            e[0],
            e[1],
            e[2],
            g[0],
            g[1],
            g[2]
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip() {
        let u = Unread { groups: [vec![1, 1, 0, 1, 2, 0], vec![], vec![0, 1]], has_body: true, tail: vec![0xEE] };
        assert_eq!(Unread::parse(&u.build()).unwrap(), u);
        let text = u.to_toml("unread.ini");
        assert!(text.contains("format = [\"0-1\", \"3\"]"));
        assert_eq!(Unread::from_toml(&text).unwrap(), u);
        // 早期作品：只有两组
        let old = Unread { groups: [vec![1, 0, 1], vec![0, 1], vec![]], has_body: false, tail: vec![] };
        let bytes = old.build();
        assert_eq!(bytes.len(), 4 + 3 + 4 + 2);
        assert_eq!(Unread::parse(&bytes).unwrap(), old);
        let text = old.to_toml("unread.ini");
        assert!(!text.contains("\nbody ="));
        assert_eq!(Unread::from_toml(&text).unwrap(), old);
        // 两组之后还有内容但读不成第三组；TOML 里删掉 body、groups：都报错。
        let mut tail = bytes;
        tail.extend([9, 0]);
        assert!(Unread::parse(&tail).is_err());
        let text = u.to_toml("unread.ini");
        for cut in ["groups = ", "body = "] {
            let without: String = text.lines().filter(|l| !l.starts_with(cut)).map(|l| format!("{l}\n")).collect();
            assert!(Unread::from_toml(&without).is_err(), "{cut}");
        }
        assert!(Unread::from_toml(&text.replace("groups = 3", "groups = 2")).is_err());
    }
}
