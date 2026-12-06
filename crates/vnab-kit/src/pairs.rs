//! 翻译文本（◇◆ 双行格式）的读法。
//!
//! 一份文本里只有四种行：空行、`//` 开头的注释、`◇编号◇种类◇原文`、`◆编号◆种类◆译文`。别的行（译文里换了行、
//! 行首多了空格、写成别的菱形……）一律报出行号，不当注释跳过；同一个编号的 ◇ 或 ◆ 出现两次也报错。
//! 编号是十进制数字，种类不能是空的、首尾不能有空白。文件开头的 BOM 可以有。

use std::collections::{BTreeMap, HashMap};

use anyhow::{Result, bail};
use vnab_core::log::Cat;

/// 一条：原文和译文。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pair {
    pub id: usize,
    pub kind: String,
    /// ◇ 行的原文。
    pub source: String,
    /// ◆ 行的译文。
    pub text: String,
}

/// 一行 ◇ 或 ◆：(行号, 编号, 种类, 内容)。
type Marked = (usize, usize, String, String);

/// 读全文，按记号分成 ◇ 行和 ◆ 行；有不认识的行、坏的行、重复的编号就报错。
fn read(text: &str) -> Result<[Vec<Marked>; 2]> {
    let mut out: [Vec<Marked>; 2] = [Vec::new(), Vec::new()];
    let mut seen: [HashMap<usize, usize>; 2] = [HashMap::new(), HashMap::new()];
    let text = text.strip_prefix('\u{FEFF}').unwrap_or(text);
    for (n, line) in text.lines().enumerate() {
        let ln = n + 1;
        if line.is_empty() || line.starts_with("//") {
            continue;
        }
        let (which, mark) = match line.chars().next() {
            Some('◇') => (0, '◇'),
            Some('◆') => (1, '◆'),
            _ => bail!(
                "{}",
                vnab_core::trf!(
                    "第 {ln} 行：只能是空行、// 注释、◇ 行或 ◆ 行（译文里的换行要写成 \\n，行首不能有空格）：{}",
                    "line {ln}: only empty lines, // comments, ◇ lines and ◆ lines are allowed (write line breaks in a translation as \\n, no leading spaces): {}",
                    short(line)
                )
            ),
        };
        let mut parts = line[mark.len_utf8()..].splitn(3, mark);
        let (Some(id), Some(kind), Some(value)) = (parts.next(), parts.next(), parts.next()) else {
            bail!("{}", vnab_core::trf!("第 {ln} 行应该是 {mark}编号{mark}种类{mark}文字", "line {ln} must be {mark}id{mark}kind{mark}text"));
        };
        let number = id.parse::<usize>().ok().filter(|_| !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit()));
        let Some(number) = number else {
            bail!("{}", vnab_core::trf!("第 {ln} 行：编号“{id}”不是数字", "line {ln}: id \"{id}\" is not a number"));
        };
        if kind.is_empty() || kind.trim() != kind {
            bail!("{}", vnab_core::trf!("第 {ln} 行：种类“{kind}”是空的或带空白", "line {ln}: kind \"{kind}\" is empty or has spaces"));
        }
        if let Some(first) = seen[which].insert(number, ln) {
            bail!(
                "{}",
                vnab_core::trf!("第 {ln} 行：编号 {id} 的 {mark} 行在第 {first} 行已经有了", "line {ln}: id {id} already has a {mark} line at line {first}")
            );
        }
        out[which].push((ln, number, kind.to_owned(), value.to_owned()));
    }
    Ok(out)
}

fn short(line: &str) -> String {
    let head: String = line.chars().take(40).collect();
    if head.len() < line.len() { format!("{head}…") } else { head }
}

/// 读翻译文本里的 ◆ 行：(编号, 种类, 译文)。
pub fn parse(text: &str) -> Result<Vec<(usize, String, String)>> {
    let [_, targets] = read(text)?;
    Ok(targets.into_iter().map(|(_, id, kind, value)| (id, kind, value)).collect())
}

/// 读翻译文本里的 ◇ 行：(编号, 种类, 原文)。
pub fn sources(text: &str) -> Result<Vec<(usize, String, String)>> {
    let [sources, _] = read(text)?;
    Ok(sources.into_iter().map(|(_, id, kind, value)| (id, kind, value)).collect())
}

/// 把 ◇◆ 成对读出来，按 ◇ 行的顺序。缺 ◇ 或缺 ◆、两行的种类不一样都报错。
pub fn pairs(text: &str) -> Result<Vec<Pair>> {
    let [sources, targets] = read(text)?;
    let mut targets: BTreeMap<usize, (usize, String, String)> = targets.into_iter().map(|(ln, id, kind, value)| (id, (ln, kind, value))).collect();
    let mut out = Vec::with_capacity(sources.len());
    for (ln, id, kind, source) in sources {
        let Some((at, k, text)) = targets.remove(&id) else {
            bail!("{}", vnab_core::trf!("第 {ln} 行：编号 {id} 没有 ◆ 行", "line {ln}: id {id} has no ◆ line"));
        };
        if k != kind {
            bail!("{}", vnab_core::trf!("第 {at} 行：编号 {id} 的种类是 {kind}，◆ 行写的是 {k}", "line {at}: id {id} is {kind}, the ◆ line says {k}"));
        }
        out.push(Pair { id, kind, source, text });
    }
    if let Some((id, (ln, ..))) = targets.into_iter().next() {
        bail!("{}", vnab_core::trf!("第 {ln} 行：编号 {id} 没有 ◇ 行", "line {ln}: id {id} has no ◇ line"));
    }
    Ok(out)
}

/// 成对的括号。
const BRACKETS: [(char, char); 7] = [('「', '」'), ('『', '』'), ('（', '）'), ('【', '】'), ('〈', '〉'), ('《', '》'), ('［', '］')];

/// 每种括号开的比闭的多几个。
fn balance(s: &str) -> [i32; BRACKETS.len()] {
    let mut n = [0; BRACKETS.len()];
    for c in s.chars() {
        for (n, (open, close)) in n.iter_mut().zip(BRACKETS) {
            *n += i32::from(c == open) - i32::from(c == close);
        }
    }
    n
}

// 下面的 torn / nameless / Review 是用户要的提醒（防止一句话被切成两条、防止漏了说话人），只发警告、不改任何输出，
// 所以可以看括号、「」的样子；该不该改由人看剧本决定。看的是刚导出的文本（各引擎自己的编号写法，
// 不一定是十进制），不是 ◇ 行的（注释等）跳过。

/// 一份双行文本里像是被切断的：一条开了括号没闭合，后面同种类的某一条才闭上（中间没有别的种类）。返回开的那条的编号。
pub fn torn(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    // 还没闭合的：编号、种类、差几个。
    let mut open: Option<(&str, &str, [i32; BRACKETS.len()])> = None;
    let text = text.strip_prefix('\u{FEFF}').unwrap_or(text);
    for line in text.lines() {
        let Some(rest) = line.strip_prefix('◇') else { continue };
        let mut parts = rest.splitn(3, '◇');
        let (Some(id), Some(kind), Some(value)) = (parts.next(), parts.next(), parts.next()) else { continue };
        // 参数里的字串本来就是一段一段的。
        if kind == "str" {
            continue;
        }
        let now = balance(value);
        let goes_on = open.filter(|o| o.1 == kind);
        if let Some((first, _, n)) = goes_on
            && n.iter().zip(now).any(|(a, b)| *a > 0 && b < 0)
        {
            out.push(first.to_owned());
        }
        open = if now.iter().any(|n| *n > 0) {
            Some((id, kind, now))
        } else if now.iter().all(|n| *n == 0) {
            goes_on
        } else {
            None
        };
    }
    out
}

/// 没有说话人的对话：正文整句是 `「…」`，前一条不是 `name`。返回编号。
pub fn nameless(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut named = false;
    let text = text.strip_prefix('\u{FEFF}').unwrap_or(text);
    for line in text.lines() {
        let Some(rest) = line.strip_prefix('◇') else { continue };
        let mut parts = rest.splitn(3, '◇');
        let (Some(id), Some(kind), Some(value)) = (parts.next(), parts.next(), parts.next()) else { continue };
        if kind == "msg" && !named && value.trim_start().starts_with('「') && value.trim_end().ends_with('」') {
            out.push(id.to_owned());
        }
        named = matches!(kind, "name" | "disp");
    }
    out
}

/// 导出时收集可疑的条目（被切断的、没有说话人的对话），最后一起报。
#[derive(Debug, Default)]
pub struct Review(std::sync::Mutex<[Vec<String>; 2]>);

impl Review {
    /// 检查一份导出的文本。
    pub fn check(&self, name: &str, text: &str) {
        let found = [torn(text), nameless(text)];
        // 别的线程拿着锁时 panic 了：清单本身还是完整的，照样记上，不能丢。
        let mut lists = self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        for (list, found) in lists.iter_mut().zip(found) {
            if !found.is_empty() {
                list.push(format!("{name}  {}", found.join(" ")));
            }
        }
    }

    /// 报出来：该不该改要看剧本。
    pub fn report(self, task: &vnab_core::task::Task) {
        let [mut torn, mut nameless] = self.0.into_inner().unwrap_or_else(std::sync::PoisonError::into_inner);
        let show = |text: String, list: &mut Vec<String>| {
            if !list.is_empty() {
                list.sort();
                task.warn_list(Cat::Check, text, list);
            }
        };
        let (files, have) = (vnab_core::log::items(torn.len(), "份文本", "files"), vnab_core::log::verb(torn.len(), "has", "have"));
        let text = vnab_core::trf!(
            "{files}中有括号跨了两条，可能被切断 — 一句话分在两页的不算错，请核对",
            "{files} {have} brackets spanning two entries, possibly cut — a line split over two pages is fine, please check"
        );
        show(text, &mut torn);
        let (files, have) = (vnab_core::log::items(nameless.len(), "份文本", "files"), vnab_core::log::verb(nameless.len(), "has", "have"));
        let text = vnab_core::trf!(
            "{files}中有对话没有说话人 — 剧本本来就没写的不算错，请核对",
            "{files} {have} spoken lines without a speaker — fine if the script names none, please check"
        );
        show(text, &mut nameless);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_cut_entries() {
        let t = "◇00000001◇msg◇「あ。\n◆00000001◆msg◆「あ。\n◇00000002◇msg◇い」\n◇00000003◇name◇（誰\n◇00000004◇msg◇う）\n◇00000005◇msg◇「え」\n◇00000006◇msg◇「お\n◇00000007◇msg◇か\n◇00000008◇msg◇き」\n";
        assert_eq!(torn(t), ["00000001", "00000006"]);
        let x = Review::default();
        x.check("a", t);
        x.check("b", "");
        assert_eq!(x.0.into_inner().unwrap(), [vec!["a  00000001 00000006"], vec!["a  00000005"]]);
        // 开头 UTF-8 BOM 不应遮蔽首条 ◇ 行，确保 torn / nameless 正常检测。
        let bom_torn = "\u{FEFF}◇00000001◇msg◇「あ\n◇00000002◇msg◇い」\n";
        assert_eq!(torn(bom_torn), ["00000001"]);
        let bom_nameless = "\u{FEFF}◇00000001◇msg◇「え」\n";
        assert_eq!(nameless(bom_nameless), ["00000001"]);
    }

    #[test]
    fn only_four_kinds_of_lines() {
        let good = "\u{FEFF}// 注释\n\n◇00000001◇msg◇原文\n◆00000001◆msg◆译文\n◇2◇name◇甲\n◆2◆name◆乙\n";
        assert_eq!(parse(good).unwrap()[0], (1, "msg".to_owned(), "译文".to_owned()));
        assert_eq!(sources(good).unwrap().len(), 2);
        let p = pairs(good).unwrap();
        assert_eq!(p[1], Pair { id: 2, kind: "name".into(), source: "甲".into(), text: "乙".into() });
        // 每种坏法都报出行号。
        for (bad, line) in [
            ("◇1◇msg◇a\n◆1◆msg◆前半\n后半\n", 3),
            ("◇1◇msg◇a\n ◆1◆msg◆x\n", 2),
            ("◇1◇msg◇a\n◆1◆msg◆x\n◆1◆msg◆y\n", 3),
            ("◇1◇msg◇a\n◇1◇msg◇b\n", 2),
            ("◆x1◆msg◆a\n", 1),
            ("◆ 1◆msg◆a\n", 1),
            ("◆1◆ msg◆a\n", 1),
            ("◆1◆msg\n", 1),
            ("◇1◇msg◇a\n◇◆1◆msg◆a\n", 2),
            ("# 注释\n", 1),
            ("a\n\u{FEFF}◆1◆msg◆a\n", 1),
        ] {
            let e = parse(bad).and_then(|_| sources(bad)).err().map(|e| e.to_string()).unwrap_or_default();
            assert!(e.contains(&format!("第 {line} 行")) || e.contains(&format!("line {line}")), "{bad:?}: {e}");
        }
        // 成对：缺一半、种类不同。
        assert!(pairs("◇1◇msg◇a\n").unwrap_err().to_string().contains('◆'));
        assert!(pairs("◆1◆msg◆a\n").unwrap_err().to_string().contains('◇'));
        assert!(pairs("◇1◇msg◇a\n◆1◆name◆a\n").unwrap_err().to_string().contains('2'));
    }
}
