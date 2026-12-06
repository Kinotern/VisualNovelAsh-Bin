//! 导入导出时的文本处理：
//!
//! * 分支交换：Commands 有多个正文时互换第 1 个与第 AdjustMsgID+1 个（导出前交换，导入前先交换以对齐导出稿、写回前按逆序换回）；
//! * 占位符完整性：对比原文与译文的占位符数量，找出被换行拆开、大小写错、括号缺失的；
//! * 行宽、行数检查：上限由配置给（MsgLengthSet、MsgLineSet），结尾换行和原文对照；只报告，不改正文；
//! * GBK 可编码检查。
//!
//! 所有提示收集进 [`Report`]，由命令行汇总显示并写入报告文件，而不是刷满整个控制台。

use std::collections::HashSet;

use anyhow::{Result, bail};

use super::MessageFile;
use super::config::Config;
use super::textfmt::Texts;
use crate::text::{self, Codepage};

#[derive(Debug, Default, Clone)]
pub struct Report {
    pub swapped: usize,
    pub placeholder_warnings: usize,
    pub length_warnings: usize,
    pub encoding_errors: usize,
    pub lines: Vec<String>,
}

impl Report {
    fn note(&mut self, line: String) {
        self.lines.push(line);
    }
}

fn escape_log(s: &str) -> String {
    s.replace('\\', "\\\\").replace('\r', "\\r").replace('\n', "\\n").replace('"', "\\\"")
}

/// 分支交换（导出前、导入前各调用一次以对齐导出稿编号）。编号越界报错。
pub fn adjust_branches(texts: &mut Texts, msg: &MessageFile, cfg: &Config, report: &mut Report) -> Result<()> {
    swap_branches(texts, msg, cfg, false, Some(report))
}

/// 分支换回（`adjust_branches` 的严格逆操作：按 Commands 逆序换回，写回二进制前调用，保证未修改往返逐字节一致）。
pub fn restore_branches(texts: &mut Texts, msg: &MessageFile, cfg: &Config) -> Result<()> {
    swap_branches(texts, msg, cfg, true, None)
}

fn swap_branches(texts: &mut Texts, msg: &MessageFile, cfg: &Config, reverse: bool, mut report: Option<&mut Report>) -> Result<()> {
    if !cfg.adjust_branches || msg.legacy.is_some() {
        return Ok(());
    }
    let indices: Vec<usize> = if reverse { (0..msg.commands.len()).rev().collect() } else { (0..msg.commands.len()).collect() };
    for ci in indices {
        let c = &msg.commands[ci];
        let other = match c.bodies.len() {
            2 => 1,
            n if n > 2 && cfg.adjust_msg_id < n => cfg.adjust_msg_id,
            _ => continue,
        };
        let (l, r) = (c.bodies[0], c.bodies[other]);
        let index = |b: i32| usize::try_from(b).ok().filter(|&b| b < texts.bodies.len());
        let (Some(li), Some(ri)) = (index(l), index(r)) else {
            bail!("{}", trf!("Commands {ci} 的正文编号 {l} / {r} 越界", "Commands {ci}: body index {l} / {r} is out of range"));
        };
        if let Some(rep) = report.as_deref_mut() {
            if cfg.adjust_details {
                rep.note(trf!("[分支交换] Command[{ci:04}] C{l:08X} ↔ C{r:08X}", "[branch swap] Command[{ci:04}] C{l:08X} ↔ C{r:08X}"));
            }
            rep.swapped += 1;
        }
        texts.bodies.swap(li, ri);
    }
    Ok(())
}

/// 导入后的检查。`original` 是导入前的文本（用来对照结尾换行与占位符）。
pub fn after_import(texts: &Texts, original: &Texts, cfg: &Config, write: Codepage, report: &mut Report) -> Result<()> {
    if cfg.placeholder_check {
        let checker = PlaceholderChecker::new(cfg);
        for (prefix, now, before) in [('A', &texts.names, &original.names), ('B', &texts.choices, &original.choices), ('C', &texts.bodies, &original.bodies)] {
            for (i, (t, o)) in now.iter().zip(before).enumerate() {
                report.placeholder_warnings += checker.check(&format!("{prefix}{i:08X}"), t, o, report);
            }
        }
    }
    if cfg.length_check {
        for (i, (body, before)) in texts.bodies.iter().zip(&original.bodies).enumerate() {
            let id = format!("C{i:08X}");
            report.length_warnings += check_length(&id, body, before.ends_with('\n'), cfg, report)?;
        }
    }
    if cfg.gbk_check && write == Codepage::Gbk {
        for (prefix, list) in [('A', &texts.names), ('B', &texts.choices), ('C', &texts.bodies)] {
            for (i, t) in list.iter().enumerate() {
                report.encoding_errors += report_unencodable(&format!("{prefix}{i:08X}"), t, write, cfg, report);
            }
        }
    }
    Ok(())
}

fn report_unencodable(id: &str, t: &str, cp: Codepage, cfg: &Config, report: &mut Report) -> usize {
    let bad = match text::unencodable(t, cp, &cfg.placeholders) {
        Ok(bad) => bad,
        Err(e) => {
            report.note(format!("[{}] {id}: {e:#}", vnab_core::tr!("编码", "encoding")));
            return 1;
        }
    };
    if bad.is_empty() {
        return 0;
    }
    let bad_set: HashSet<char> = bad.into_iter().collect();
    let (mut line, mut column, mut reported) = (1usize, 1usize, 0usize);
    let advance = |s: &str, line: &mut usize, column: &mut usize| {
        for c in s.chars() {
            if c == '\n' {
                *line += 1;
                *column = 1;
            } else {
                *column += 1;
            }
        }
    };
    let mut rest = t;
    while !rest.is_empty() {
        if let Some((name, _)) = cfg.placeholders.items.iter().filter(|(n, _)| !n.is_empty() && rest.starts_with(n.as_str())).max_by_key(|(n, _)| n.len()) {
            advance(name, &mut line, &mut column);
            rest = &rest[name.len()..];
            continue;
        }
        if rest.starts_with("{\\x")
            && let Some(close) = rest.find('}')
        {
            let token = &rest[..=close];
            advance(token, &mut line, &mut column);
            rest = &rest[close + 1..];
            continue;
        }
        let Some(c) = rest.chars().next() else { break };
        if bad_set.contains(&c) {
            reported += 1;
            report.note(trf!(
                "[编码] {id} 第 {line} 行第 {column} 字：U+{:04X} “{c}” {} 无法表示",
                "[encoding] {id} line {line} char {column}: U+{:04X} \"{c}\" cannot be represented in {}",
                c as u32,
                cp.name()
            ));
        }
        advance(&rest[..c.len_utf8()], &mut line, &mut column);
        rest = &rest[c.len_utf8()..];
    }
    reported
}

fn blank(s: &str) -> bool {
    s.trim().is_empty()
}

/// 去掉末尾的空行后剩几行。
fn content_lines(lines: &[&str]) -> usize {
    let mut n = lines.len();
    while n > 0 && blank(lines[n - 1]) {
        n -= 1;
    }
    n
}

/// 一行有几个字：每个字符算 1，占位符按配置的 `_Len`（没写就报错，不知道它画多宽）。
fn width(line: &str, cfg: &Config) -> Result<usize> {
    let (mut width, mut rest) = (0, line);
    while let Some(c) = rest.chars().next() {
        match cfg.placeholders.items.iter().find(|(k, _)| rest.starts_with(k.as_str())) {
            Some((k, _)) => {
                let Some(w) = cfg.widths.get(k) else {
                    bail!(
                        "{}",
                        trf!(
                            "行宽检查要知道占位符 {k} 算几个字：在配置里写 {k}_Len",
                            "the line width check needs the width of placeholder {k}: set {k}_Len in the config"
                        )
                    );
                };
                width += w;
                rest = &rest[k.len()..];
            }
            None => {
                width += 1;
                rest = &rest[c.len_utf8()..];
            }
        }
    }
    Ok(width)
}

fn check_length(id: &str, text: &str, trailing: bool, cfg: &Config, report: &mut Report) -> Result<usize> {
    let mut warnings = 0;
    let mut warn = |s: String| {
        warnings += 1;
        report.note(s);
    };
    if trailing && !blank(text) && !text.ends_with('\n') {
        warn(trf!("[结构] {id} 结尾缺少原文有的换行 \\n", "[structure] {id} lacks the trailing newline \\n the original has"));
    }
    let lines: Vec<&str> = text.split('\n').collect();
    let content = content_lines(&lines);
    if let Some(max) = cfg.max_lines.filter(|&m| content > m) {
        warn(tr!(format!("[行数] {id} 有 {content} 行 > {max}"), format!("[lines] {id} has {content} {} > {max}", vnab_core::log::noun(content, "lines"))));
    }
    if let Some(max) = cfg.line_width {
        for (i, l) in lines[..content].iter().enumerate() {
            let w = width(l, cfg)?;
            if w > max {
                warn(tr!(
                    format!("[行宽] {id} 第 {} 行 {w} 字 > {max}", i + 1),
                    format!("[line width] {id} line {}: {w} {} > {max}", i + 1, vnab_core::log::noun(w, "chars"))
                ));
            }
        }
    }
    Ok(warnings)
}

/// 占位符完整性检查。
struct PlaceholderChecker {
    names: Vec<String>,
    /// 与 `names` 对应的字符数组（预先拆好，避免逐位置分配）。
    chars: Vec<Vec<char>>,
}

impl PlaceholderChecker {
    fn new(cfg: &Config) -> Self {
        let mut names: Vec<String> = cfg.placeholders.items.iter().map(|(n, _)| n.clone()).filter(|n| !n.is_empty()).collect();
        names.sort_by(|a, b| b.chars().count().cmp(&a.chars().count()).then_with(|| a.cmp(b)));
        let chars = names.iter().map(|n| n.chars().collect()).collect();
        Self { names, chars }
    }

    fn exact(&self, t: &[char], at: usize) -> Option<usize> {
        self.chars.iter().position(|n| t[at..].starts_with(n))
    }

    fn count(&self, t: &[char]) -> Vec<usize> {
        let mut counts = vec![0; self.names.len()];
        let mut at = 0;
        while at < t.len() {
            match self.exact(t, at) {
                Some(i) => {
                    counts[i] += 1;
                    at += self.chars[i].len();
                }
                None => at += 1,
            }
        }
        counts
    }

    /// 允许中间夹换行（及其后的缩进）、忽略大小写地匹配；返回 (结束位置, 是否被换行拆开, 是否大小写不对)。
    fn fuzzy(t: &[char], at: usize, pattern: &[char]) -> Option<(usize, bool, bool)> {
        let (mut end, mut split, mut case) = (at, false, false);
        for (i, &p) in pattern.iter().enumerate() {
            if i > 0 && end < t.len() && matches!(t[end], '\r' | '\n') {
                split = true;
                end += 1;
                while end < t.len() && matches!(t[end], '\r' | '\n' | '　' | ' ' | '\t') {
                    end += 1;
                }
            }
            let c = *t.get(end)?;
            if !c.to_lowercase().eq(p.to_lowercase()) {
                return None;
            }
            case |= c != p;
            end += 1;
        }
        Some((end, split, case))
    }

    fn check(&self, id: &str, text: &str, original: &str, report: &mut Report) -> usize {
        let t: Vec<char> = text.chars().collect();
        let mut warnings = 0;
        let (want, got) = (self.count(&original.chars().collect::<Vec<_>>()), self.count(&t));
        for (i, name) in self.names.iter().enumerate() {
            if want[i] != got[i] {
                warnings += 1;
                let what = if got[i] < want[i] { tr!("少了", "missing") } else { tr!("多了", "extra") };
                report.note(trf!(
                    "[占位符] {id} {name}：{what} {} 个（原文 {}，译文 {}）",
                    "[placeholder] {id} {name}: {what} {} (original {}, translation {})",
                    want[i].abs_diff(got[i]),
                    want[i],
                    got[i]
                ));
            }
        }
        let token = |c: char| c.is_alphanumeric() || c == '_';
        let paired = |p: &[char]| {
            p.len() > 2
                && matches!(
                    (p[0], p[p.len() - 1]),
                    ('[', ']') | ('{', '}') | ('<', '>') | ('(', ')') | ('［', '］') | ('（', '）') | ('「', '」') | ('『', '』')
                )
        };
        let mut at = 0;
        while at < t.len() {
            if let Some(i) = self.exact(&t, at) {
                at += self.chars[i].len();
                continue;
            }
            let mut consumed = 0;
            for (name, p) in self.names.iter().zip(&self.chars) {
                let shown = |end: usize| escape_log(&t[at..end].iter().collect::<String>());
                if let Some((end, split, case)) = Self::fuzzy(&t, at, p) {
                    warnings += 1;
                    let detail = match (split, case) {
                        (true, true) => tr!("被换行拆开且大小写不对", "split by a line break and wrong case"),
                        (true, false) => tr!("被换行拆开", "split by a line break"),
                        _ => tr!("大小写不对", "wrong case"),
                    };
                    report.note(trf!("[占位符] {id} {name}：{detail}，实际是“{}”", "[placeholder] {id} {name}: {detail}, actual \"{}\"", shown(end)));
                    consumed = end - at;
                    break;
                }
                if !paired(p) {
                    continue;
                }
                let (open, close) = (p[0], p[p.len() - 1]);
                if let Some((end, _, _)) = Self::fuzzy(&t, at, &p[..p.len() - 1])
                    && (end == t.len() || !token(t[end]))
                    && !t[end..].iter().take_while(|&&c| c != open && c != '\r' && c != '\n').any(|&c| c == close)
                {
                    warnings += 1;
                    report.note(trf!(
                        "[占位符] {id} {name}：缺少右括号，实际是“{}”",
                        "[placeholder] {id} {name}: missing closing bracket, actual \"{}\"",
                        shown(end)
                    ));
                    consumed = end - at;
                    break;
                }
                if (at == 0 || (!token(t[at - 1]) && t[at - 1] != open))
                    && let Some((end, _, _)) = Self::fuzzy(&t, at, &p[1..])
                {
                    warnings += 1;
                    report.note(trf!(
                        "[占位符] {id} {name}：缺少左括号，实际是“{}”",
                        "[placeholder] {id} {name}: missing opening bracket, actual \"{}\"",
                        shown(end)
                    ));
                    consumed = end - at;
                    break;
                }
            }
            at += consumed.max(1);
        }
        warnings
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::msg::config::DEFAULT_INI;

    fn cfg() -> Config {
        Config::parse(DEFAULT_INI).unwrap()
    }

    /// 行宽、行数只按配置的上限报告；占位符没写宽度就报错，不猜。
    #[test]
    fn length_check_reports_only() {
        let mut c = Config { length_check: true, line_width: Some(5), max_lines: Some(2), ..cfg() };
        let original = Texts { names: vec![], choices: vec![], bodies: vec!["x\n".into(), "[FirstName]".into()] };
        let now = Texts { bodies: vec!["一二三四五六\nb\nc".into(), "ok".into()], ..original.clone() };
        let mut r = Report::default();
        after_import(&now, &original, &c, Codepage::Cp932, &mut r).unwrap();
        // 超宽、超行数、少了结尾换行；第二条少了占位符。
        assert_eq!((r.length_warnings, r.placeholder_warnings), (3, 1), "{:?}", r.lines);
        let with_name = Texts { bodies: vec!["x\n".into(), "[FirstName]".into()], ..original.clone() };
        assert!(after_import(&with_name, &original, &c, Codepage::Cp932, &mut Report::default()).is_err());
        c.widths.insert("[FirstName]".into(), 9);
        let mut r = Report::default();
        after_import(&with_name, &original, &c, Codepage::Cp932, &mut r).unwrap();
        assert_eq!(r.length_warnings, 1);
    }

    #[test]
    fn placeholder_split() {
        let mut r = Report::default();
        let n = PlaceholderChecker::new(&cfg()).check("C0", "[First\nName]です", "[FirstName]です", &mut r);
        assert!(n >= 1, "{:?}", r.lines);
    }

    #[test]
    fn adjust_and_restore_branches_round_trip() {
        let mut c = cfg();
        c.adjust_branches = true;
        c.adjust_msg_id = 1;
        // 两条命令共享正文槽位 1：只有逆序还原才能回到原样。
        let msg = MessageFile {
            version: b"4.0".to_vec(),
            encrypted: 0,
            key: 0,
            legacy: None,
            names: vec![],
            choices: vec![],
            bodies: vec![
                crate::msg::Body { text: b"A".to_vec(), voices: vec![], extra: vec![] },
                crate::msg::Body { text: b"B".to_vec(), voices: vec![], extra: vec![] },
                crate::msg::Body { text: b"C".to_vec(), voices: vec![], extra: vec![] },
            ],
            commands: vec![crate::msg::Command { name: -1, bodies: vec![0, 1] }, crate::msg::Command { name: -1, bodies: vec![1, 2] }],
            trailing: vec![],
        };
        let orig = Texts { names: vec![], choices: vec![], bodies: vec!["A".into(), "B".into(), "C".into()] };
        let mut texts = orig.clone();
        let mut r = Report::default();
        adjust_branches(&mut texts, &msg, &c, &mut r).unwrap();
        assert_eq!(r.swapped, 2);
        assert_eq!(texts.bodies, vec!["B", "C", "A"]);
        restore_branches(&mut texts, &msg, &c).unwrap();
        assert_eq!(texts, orig);
    }

    #[test]
    fn report_unencodable_skips_placeholders_and_escapes() {
        let mut c = cfg();
        c.placeholders.items.push(("[♥]".into(), vec![0xF0, 0x40]));
        let mut r = Report::default();
        // 占位符 [♥] 与 {\xFA40} 不算无法编码；只有真正正文的 ♥ 报 1 处。
        let n = report_unencodable("C0", "[♥]{\\xFA40}你好♥", Codepage::Gbk, &c, &mut r);
        assert_eq!(n, 1, "{:?}", r.lines);
        assert_eq!(r.lines.len(), 1);
    }
}
