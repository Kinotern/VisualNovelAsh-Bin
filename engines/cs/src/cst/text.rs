//! 场景翻译文本（◇◆ 双行格式）：一个剧本（CST）一个文本，按剧本里的顺序一条一条列出。
//!
//! ```text
//! ◇00000000◇name◇久司朗                     ◆00000000◆name◆久司朗          说话人（记录本身，在哪出现就在哪改）
//! ◇00000001◇msg◇どうやら……ままに\n伝えざる…    ◆00000001◆msg◆译文             一句正文：连续的正文记录合成一条
//! // choice: 1 -> HD_06Ha
//! ◇00000002◇choice◇光理にかけたい            ◆00000002◆choice◆译文           选项的文字（编号、跳转目标不动）
//! ```
//!
//! - 引擎把连续的几条正文记录接着显示在同一个对话框里（后面一条用开头的 `\n` 换行），所以它们是一句话，合成一条；
//!   回注时按译文重建：原来一行一条的，译文有几行（几个 `\n`）就写成几条，条数可以和原来不同。
//! - 句尾的控制码（`\@` 这类“反斜杠 + 符号”）不写进文本，回注时原样补回；句中的码照抄。
//! - ◇ 行是原文，要和剧本里的一样；◆ 行是译文。`//` 开头的行是注释。编号是这个剧本里的第几条（十六进制）。
//!   有一行对不上（格式坏、编号越界、种类不符、原文不符、重复、缺条）整份报错，什么都不写。
//! - 记录里的控制字符写成 `{\xHH}`。
//!
//! 选项：选择命令（`select`、`fselect`）后面接着的命令记录，每条是 `编号 跳转目标 文字`，前面可以有 `if 条件`；到第一条
//! 不是命令的记录或不足三段的命令为止（系统脚本 sscript 处理这两个命令的函数就是这样取的；
//! 分段照 native 519：空格分开，括号里的不分，cs2.exe 0x4B2630）。别的命令即使长得像也不是选项。

use std::fmt::Write as _;

use anyhow::{Context, Result, bail, ensure};

use super::{DEBUG_FILE, DEBUG_LINE, Record, Scene};

/// 开选项的命令。
const OPENERS: [&str; 2] = ["select", "fselect"];

/// 命令的各段（字节区间）：空格分开，括号里的不分；字母后面紧跟 `(` 时在括号前断开（`if(…)`）。
pub fn tokens(cmd: &str) -> Vec<std::ops::Range<usize>> {
    let mut out = Vec::new();
    let mut start: Option<usize> = None;
    let mut depth = 0usize;
    let mut prev = ' ';
    for (i, c) in cmd.char_indices() {
        if depth > 0 {
            match c {
                '(' => depth += 1,
                ')' => depth -= 1,
                _ => {}
            }
        } else if c == ' ' {
            out.extend(start.take().map(|s| s..i));
        } else {
            if c == '(' {
                if prev.is_ascii_alphabetic()
                    && let Some(s) = start.take()
                {
                    out.push(s..i);
                }
                depth = 1;
            }
            start.get_or_insert(i);
        }
        prev = c;
    }
    out.extend(start.map(|s| s..cmd.len()));
    out
}

/// 一个选项。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Choice {
    /// 开选项的命令是第几条记录。
    pub opener: usize,
    pub number: String,
    pub target: String,
    /// `if` 的条件（原样）。
    pub cond: Option<String>,
    /// 文字在命令里的位置。
    pub text: std::ops::Range<usize>,
}

/// `编号 目标 文字`（前面可以有 `if 条件`）；不足三段是 None。
fn option_of(opener: usize, cmd: &str) -> Option<Choice> {
    let t = tokens(cmd);
    let word = |i: usize| t.get(i).map(|r| &cmd[r.clone()]);
    let (cond, at) = if word(0) == Some("if") { (Some(word(1)?.to_owned()), 2) } else { (None, 0) };
    Some(Choice { opener, number: word(at)?.to_owned(), target: word(at + 1)?.to_owned(), cond, text: t.get(at + 2)?.clone() })
}

/// 剧本里的全部选项：(第几条记录, 选项)，按记录顺序。
pub fn choices(records: &[Record]) -> Result<Vec<(usize, Choice)>> {
    let mut out: Vec<(usize, Choice)> = Vec::new();
    for (i, r) in records.iter().enumerate() {
        let Record::Command(c) = r else { continue };
        if !tokens(c).first().is_some_and(|t| OPENERS.contains(&&c[t.clone()])) {
            continue;
        }
        let before = out.len();
        for (j, r) in records.iter().enumerate().skip(i + 1) {
            match r {
                Record::Debug { kind: DEBUG_FILE | DEBUG_LINE, .. } => {}
                Record::Command(c) => match option_of(i, c) {
                    Some(o) => out.push((j, o)),
                    None => break,
                },
                _ => break,
            }
        }
        ensure!(
            out.len() > before,
            "{}",
            trf!("第 {i} 条记录的 {c} 后面没有选项（编号 目标 文字）", "no options (number target text) follow {c} (record {i})")
        );
    }
    Ok(out)
}

/// 记录文本 → 单行（控制字符转义）。
fn line_text(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        if c.is_ascii_control() {
            let mut b = [0; 4];
            let _ = write!(out, "{{\\x{}}}", crate::io::hex(c.encode_utf8(&mut b).as_bytes()));
        } else {
            out.push(c);
        }
    }
    out
}

/// 句尾的控制码：一串“反斜杠 + ASCII 符号”（如 `\@`）。返回 (正文, 句尾码)。
fn split_tail(text: &str) -> (&str, &str) {
    let mut end = text.len();
    while end >= 2 {
        let b = text.as_bytes();
        if b[end - 2] == b'\\' && b[end - 1].is_ascii_punctuation() && b[end - 1] != b'\\' {
            end -= 2;
        } else {
            break;
        }
    }
    text.split_at(end)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Name,
    Msg,
    Choice,
}

impl Kind {
    fn tag(self) -> &'static str {
        match self {
            Kind::Name => "name",
            Kind::Msg => "msg",
            Kind::Choice => "choice",
        }
    }
}

/// 文本里的一条：用到的记录（正文是连续的几条）、显示的文字、句尾码。
struct Entry {
    kind: Kind,
    records: Vec<usize>,
    text: String,
    tail: String,
    choice: Option<Choice>,
}

/// 没有可翻译的字：空的，或只有空白（含全角空格）和换行码 `\n`（如只用来等点击的 `"\n "`）。
fn blank(text: &str) -> bool {
    text.replace("\\n", "").chars().all(char::is_whitespace)
}

fn entries(scene: &Scene) -> Result<Vec<Entry>> {
    let mut out = all_entries(scene)?;
    out.retain(|e| !blank(&e.text));
    Ok(out)
}

fn all_entries(scene: &Scene) -> Result<Vec<Entry>> {
    let options: std::collections::BTreeMap<usize, Choice> = choices(&scene.records)?.into_iter().collect();
    let mut out: Vec<Entry> = Vec::new();
    let mut i = 0;
    let recs = &scene.records;
    while i < recs.len() {
        match &recs[i] {
            Record::Name(n) => out.push(Entry { kind: Kind::Name, records: vec![i], text: line_text(n), tail: String::new(), choice: None }),
            Record::Message(_) => {
                // 连续的正文记录是一句话。
                let start = i;
                let mut joined = String::new();
                while let Some(Record::Message(m)) = recs.get(i) {
                    joined.push_str(m);
                    i += 1;
                }
                // 全是空记录（只起占位作用）的不写出；只有空白的由 [`entries`] 去掉。
                if !joined.is_empty() {
                    let (body, tail) = split_tail(&joined);
                    out.push(Entry { kind: Kind::Msg, records: (start..i).collect(), text: line_text(body), tail: tail.to_owned(), choice: None });
                }
                continue;
            }
            Record::Command(c) => {
                if let Some(o) = options.get(&i) {
                    let text = line_text(&c[o.text.clone()]);
                    out.push(Entry { kind: Kind::Choice, records: vec![i], text, tail: String::new(), choice: Some(o.clone()) });
                }
            }
            _ => {}
        }
        i += 1;
    }
    Ok(out)
}

/// 导出一个剧本的翻译文本。
pub fn export_text(scene: &Scene) -> Result<String> {
    let mut out = String::new();
    for (k, e) in entries(scene)?.iter().enumerate() {
        if let Some(o) = &e.choice {
            let cond = o.cond.as_ref().map(|c| format!("if {c} ")).unwrap_or_default();
            let _ = writeln!(out, "//! choice: {cond}{} -> {}", o.number, o.target);
        }
        let (tag, t) = (e.kind.tag(), &e.text);
        let _ = writeln!(out, "◇{k:08X}◇{tag}◇{t}\n◆{k:08X}◆{tag}◆{t}\n");
    }
    Ok(out)
}

/// 导入结果。
#[derive(Debug, Default, Clone)]
pub struct Imported {
    /// 读到的 ◆ 行。
    pub names: usize,
    pub choices: usize,
    pub messages: usize,
    /// 实际改动的条数。
    pub changed: usize,
}

/// 一行 `<m>########<m>tag<m>文本`；不是 `<m>` 开头的返回 None，开头对而格式不对的报错。
fn parse_marked(line: &str, m: char) -> Result<Option<(usize, &str, &str)>> {
    let Some(rest) = line.strip_prefix(m) else { return Ok(None) };
    let parsed = (|| {
        let index = usize::from_str_radix(rest.get(..8)?, 16).ok()?;
        let (tag, text) = rest.get(8..)?.strip_prefix(m)?.split_once(m)?;
        Some((index, tag, text))
    })();
    parsed.map(Some).with_context(|| trf!("{m} 行应该是 {m}编号（8 位十六进制）{m}种类{m}文字", "a {m} line must be {m}id (8 hex digits){m}kind{m}text"))
}

/// `text` 里 `\n` 出现的位置（字节）。
fn newlines(text: &str) -> Vec<usize> {
    text.match_indices("\\n").map(|(p, _)| p).collect()
}

/// 按译文重建一句的正文记录（条数可以和原来不同）：
/// - 原来一行一条（后面几条都以 `\n` 开头、条内没有别的 `\n`）：译文在每个 `\n` 前切开，有几行就几条；
/// - 原来只有一条：还是一条；
/// - 原来的分界不全在 `\n` 上：每个分界都在 `\n` 上、`\n` 个数没变时按原来的分界切，否则分不出各条，报错。
fn redistribute(old: &[&str], new: &str) -> Result<Vec<String>> {
    let by_lines = |text: &str| -> Vec<String> {
        let cuts = newlines(text);
        let mut out = Vec::new();
        let mut from = 0;
        for c in cuts.into_iter().filter(|&c| c > 0) {
            out.push(text[from..c].to_owned());
            from = c;
        }
        out.push(text[from..].to_owned());
        out
    };
    if old.len() == 1 {
        return Ok(vec![new.to_owned()]);
    }
    let one_per_line = old[1..].iter().all(|p| p.starts_with("\\n")) && old.iter().all(|p| newlines(p).iter().all(|&i| i == 0));
    if one_per_line {
        return Ok(by_lines(new));
    }
    let joined: String = old.concat();
    let (old_nl, new_nl) = (newlines(&joined), newlines(new));
    let mut cuts = Vec::new();
    let mut at = 0;
    for piece in &old[..old.len() - 1] {
        at += piece.len();
        cuts.push(old_nl.iter().position(|&p| p == at));
    }
    if old_nl.len() == new_nl.len() && cuts.iter().all(Option::is_some) {
        let mut out = Vec::new();
        let mut from = 0;
        for j in cuts.into_iter().flatten() {
            out.push(new[from..new_nl[j]].to_owned());
            from = new_nl[j];
        }
        out.push(new[from..].to_owned());
        return Ok(out);
    }
    bail!(
        "{}",
        tr!(
            format!("这一句原来分成 {} 条记录，分界不都在换行（\\n）上，译文分不回去；保持 \\n 的个数，或用 scr export 改反汇编", old.len()),
            format!(
                "this line is stored as {} {} whose boundaries are not all at line breaks (\\n), so the translation cannot be split back; keep the number of \\n, or edit the disassembly (scr export)",
                old.len(),
                vnab_core::log::noun(old.len(), "records")
            )
        )
    )
}

/// 把 ◆ 行写回剧本（只改内存里的记录，之后 `build`）。有一处不匹配就报错，剧本不动。
pub fn import_text(scene: &mut Scene, text: &str) -> Result<Imported> {
    if let Some(t) = scene.undecodable() {
        crate::text::check_decodable(&t, scene.codepage)?;
    }
    let list = entries(scene)?;
    let mut stats = Imported::default();
    // (起始记录, 原来几条, 换成的记录)
    let mut edits: Vec<(usize, usize, Vec<Record>)> = Vec::new();
    let mut seen = vec![false; list.len()];
    // 上一条 ◇ 行（原文）。
    let mut source: Option<(usize, String, String)> = None;
    for (n, line) in text.lines().enumerate() {
        let line = line.strip_prefix('\u{FEFF}').unwrap_or(line);
        let at = || trf!("第 {} 行：{line}", "line {}: {line}", n + 1);
        if let Some((index, tag, orig)) = parse_marked(line, '◇').with_context(at)? {
            ensure!(source.is_none(), "{}: {}", at(), tr!("前面一条 ◇ 行没有配对的 ◆ 行", "the previous ◇ line has no matching ◆ line"));
            source = Some((index, tag.to_owned(), orig.to_owned()));
            continue;
        }
        let Some((index, tag, new)) = parse_marked(line, '◆').with_context(at)? else {
            ensure!(
                line.trim().is_empty() || line.starts_with("//"),
                "{}: {}",
                at(),
                tr!("既不是 ◇ / ◆ 行也不是注释（译文里的换行要写 \\n）", "neither a ◇ / ◆ line nor a comment (write line breaks as \\n)")
            );
            continue;
        };
        let e = list.get(index).with_context(|| trf!("{}：编号超出这个剧本的范围", "{}: the number is out of range for this scene", at()))?;
        ensure!(e.kind.tag() == tag, "{}: {}", at(), trf!("这一条是 {}", "this entry is {}", e.kind.tag()));
        let orig = source.take().filter(|s| s.0 == index && s.1 == tag);
        ensure!(
            orig.is_some_and(|s| s.2 == e.text),
            "{}: {}",
            at(),
            trf!(
                "前面没有 ◇ 行，或者 ◇ 行和剧本里的不一样（剧本里是“{}”；文本是别的版本导出的？重新导出后把译文挪过去）",
                "there is no ◇ line before it, or it differs from the scene (which has \"{}\"; exported from another version? re-export and move the translation over)",
                e.text
            )
        );
        ensure!(!std::mem::replace(&mut seen[index], true), "{}: {}", at(), tr!("这一条写了两次", "this entry appears twice"));
        match e.kind {
            Kind::Name => stats.names += 1,
            Kind::Msg => stats.messages += 1,
            Kind::Choice => stats.choices += 1,
        }
        // 没改的行连内存里的记录都不动。
        if e.text == new {
            continue;
        }
        crate::text::check_decodable(new, scene.codepage).with_context(at)?;
        stats.changed += 1;
        let first = e.records[0];
        let records = match e.kind {
            Kind::Name => vec![Record::Name(new.to_owned())],
            Kind::Choice => vec![Record::Command(replace_option(scene.records[first].text(), e, new).with_context(at)?)],
            Kind::Msg => {
                let old: Vec<&str> = e.records.iter().map(|&r| scene.records[r].text()).collect();
                redistribute(&old, &format!("{new}{}", e.tail)).with_context(at)?.into_iter().map(Record::Message).collect()
            }
        };
        edits.push((first, e.records.len(), records));
    }
    ensure!(source.is_none(), "{}", tr!("文件末尾的 ◇ 行没有配对的 ◆ 行", "trailing ◇ line at end of file has no matching ◆ line"));
    if let Some(k) = seen.iter().position(|s| !s) {
        let missing = seen.iter().filter(|s| !**s).count();
        bail!(
            "{}",
            tr!(
                format!("缺了 {missing} 条（第一条是 {k:08X}：{}）；不翻译的也要留着", list[k].text),
                format!(
                    "{missing} {} {} missing (the first is {k:08X}: {}); keep untranslated ones too",
                    vnab_core::log::noun(missing, "entries"),
                    vnab_core::log::verb(missing, "is", "are"),
                    list[k].text
                )
            )
        );
    }
    // 正文的条数可能变了：按起始位置升序单遍重建，避免多次 Vec::splice 反复搬移尾部。
    if !edits.is_empty() {
        edits.sort_unstable_by_key(|(s, _, _)| *s);
        let old = std::mem::take(&mut scene.records);
        let delta: isize = edits.iter().map(|(_, len, recs)| recs.len() as isize - *len as isize).sum();
        let cap = (old.len() as isize + delta).max(0) as usize;
        let mut rebuilt = Vec::with_capacity(cap);
        let mut it = old.into_iter();
        let mut cursor = 0usize;
        for (start, len, records) in edits {
            while cursor < start {
                if let Some(rec) = it.next() {
                    rebuilt.push(rec);
                }
                cursor += 1;
            }
            rebuilt.extend(records);
            for _ in 0..len {
                let _ = it.next();
                cursor += 1;
            }
        }
        rebuilt.extend(it);
        scene.records = rebuilt;
    }
    Ok(stats)
}

/// 换掉选项的文字。引擎按空格分段取第三段：译文里有空格之类分成两段的，引擎只会显示前一半，报错。
fn replace_option(cmd: &str, e: &Entry, new: &str) -> Result<String> {
    let o = e.choice.as_ref().context("choice")?;
    let out = format!("{}{new}{}", &cmd[..o.text.start], &cmd[o.text.end..]);
    let same = option_of(o.opener, &out).is_some_and(|b| b.number == o.number && b.target == o.target && out[b.text.clone()] == *new);
    ensure!(
        same,
        "{}",
        tr!("选项的文字里不能有空格、不成对的括号（引擎按空格分段）", "option text cannot contain spaces or unbalanced brackets (the engine splits at spaces)")
    );
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::super::tests::sample;
    use super::*;

    #[test]
    fn export_import() {
        // 样本再加一条正文，和后面以 \n 开头的那条连成一句。
        let mut scene = Scene::parse(&sample()).unwrap();
        scene.records.insert(5, Record::Message("前の行".into()));
        let file = Scene::new(scene.records.clone(), crate::text::Codepage::Cp932).build().unwrap();
        let mut scene = Scene::parse(&file).unwrap();
        let text = export_text(&scene).unwrap();
        // 说话人就地列出；句尾的 \@ 不写出；连续的两条正文合成一句。
        assert!(text.starts_with("◇00000000◇name◇久司朗\n◆00000000◆name◆久司朗\n\n◇00000001◇msg◇「[能力/ギフト]だ」\n"));
        assert!(text.contains("◇00000002◇msg◇前の行\\n続きの行。\n"));
        assert!(text.contains("//! choice: 1 -> HD_06Ha\n◇00000005◇choice◇光理にかけたい\n"));
        assert!(!text.contains("; Scene") && !text.contains("\\@"));
        // 原样导入：什么都不变。
        let stats = import_text(&mut scene, &text).unwrap();
        assert_eq!((stats.names, stats.choices, stats.messages, stats.changed), (3, 2, 4, 0));
        assert_eq!(scene.build().unwrap(), file);
        // 改：句尾 \@ 补回；合并的一句按 \n 分回两条；\n 个数不同时整句放第一条。
        let edited = text
            .replace("◆00000001◆msg◆「[能力/ギフト]だ」", "◆00000001◆msg◆「是[能力/天赋]」")
            .replace("◆00000002◆msg◆前の行\\n続きの行。", "◆00000002◆msg◆前一行\\n后续的行。")
            .replace("◆00000003◆name◆姫乃＠少女", "◆00000003◆name◆姬乃＠少女")
            .replace("◆00000006◆choice◆光理の中に出したい", "◆00000006◆choice◆射在里面");
        // 有一行对不上就整份报错，剧本不动。
        let before = scene.records.clone();
        for bad in [
            edited.clone() + "◇00000099◇msg◇x\n◆00000099◆msg◆越界\n",
            edited.clone() + "◇00000001◇name◇x\n◆00000001◆name◆种类不符\n",
            edited.clone() + "◆0000001◆msg◆编号不够长\n",
            edited.clone() + "◇00000002◇msg◇前の行\\n続きの行。\n◆00000002◆msg◆写了两次\n",
            edited.clone() + "译文断成了两行\n",
            edited.replace("◇00000001◇msg◇", "◇00000001◇msg◇不同"),
            edited.replacen("◇00000001◇msg◇「[能力/ギフト]だ」\n", "", 1),
            edited.replacen("◇00000001◇msg◇「[能力/ギフト]だ」\n◆00000001◆msg◆「是[能力/天赋]」\n", "", 1),
            edited.replace("◆00000006◆choice◆射在里面", "◆00000006◆choice◆射 在里面"),
        ] {
            assert!(import_text(&mut scene, &bad).is_err(), "{bad}");
            assert_eq!(scene.records, before);
        }
        let stats = import_text(&mut scene, &edited).unwrap();
        assert_eq!(stats.changed, 4, "{stats:?}");
        assert_eq!(scene.records[3], Record::Message("「是[能力/天赋]」\\@".into()));
        assert_eq!(scene.records[5], Record::Message("前一行".into()));
        assert_eq!(scene.records[6], Record::Message("\\n后续的行。".into()));
        assert_eq!(scene.records[8], Record::Name("姬乃＠少女".into()));
        assert_eq!(scene.records[13], Record::Command("2 HD_06Hb 射在里面".into()));
        let again = export_text(&scene).unwrap();
        let one = import_text(&mut scene, &again.replace("◆00000002◆msg◆前一行\\n后续的行。", "◆00000002◆msg◆一整行")).unwrap();
        assert_eq!(one.changed, 1);
        // 两条合成了一条，后面的记录前移。
        assert_eq!((&scene.records[5], &scene.records[6]), (&Record::Message("一整行".into()), &Record::Input));
        // 译文写成 GBK（cp932 里没有“赋”这类字）。
        scene.codepage = crate::text::Codepage::Gbk;
        let back = Scene::parse_with(&scene.build().unwrap(), crate::text::Codepage::Gbk).unwrap();
        assert_eq!(back.records, scene.records);
    }

    /// 只有空白、换行码的正文（如 `"\n "`）不列；旧文本的原文不匹配时不写。
    #[test]
    fn blanks_and_stale_text() {
        let recs = vec![Record::Message("\\n ".into()), Record::Input, Record::Name("　".into()), Record::Message("本文".into()), Record::Input];
        let file = Scene::new(recs, crate::text::Codepage::Cp932).build().unwrap();
        let mut scene = Scene::parse(&file).unwrap();
        let text = export_text(&scene).unwrap();
        assert_eq!(text, "◇00000000◇msg◇本文\n◆00000000◆msg◆本文\n\n");
        let only = Scene::parse(&Scene::new(vec![Record::Message("\\n　".into())], crate::text::Codepage::Cp932).build().unwrap()).unwrap();
        assert!(export_text(&only).unwrap().is_empty());
        // 旧版本导出的（编号 0 是那条空白的）：原文对不上，报错。
        let old = "◇00000000◇msg◇\\n \n◆00000000◆msg◆译文\n";
        assert!(import_text(&mut scene, old).is_err());
        let ok = import_text(&mut scene, "// 注释\n//! 工具注释\n◇00000000◇msg◇本文\n◆00000000◆msg◆译文\n").unwrap();
        assert_eq!(ok.changed, 1);
    }

    /// 选项只认选择命令后面的；别的命令长得像也不是。带 `if` 的、调试记录、到哪里为止。
    #[test]
    fn choices_follow_select_commands() {
        let c = |s: &str| Record::Command(s.into());
        let recs = vec![
            c("1 X 不是选项"),
            c("fselect 18"),
            c("1 A ああ い"),
            Record::Debug { kind: DEBUG_LINE, text: "3".into() },
            c("if (#1 == 2) 2 B うう"),
            c("next Z"),
            c("3 C 不是选项"),
            c("select"),
            c("1 D え"),
            Record::Input,
            c("2 E 不是选项"),
        ];
        let got: Vec<(usize, String, String, Option<String>)> =
            choices(&recs).unwrap().into_iter().map(|(i, o)| (i, o.target.clone(), recs[i].text()[o.text.clone()].to_owned(), o.cond)).collect();
        assert_eq!(got, [(2, "A".into(), "ああ".into(), None), (4, "B".into(), "うう".into(), Some("(#1 == 2)".into())), (8, "D".into(), "え".into(), None),]);
        assert!(choices(&[c("select"), Record::Input]).is_err(), "没有选项");
        let words = |s: &str| tokens(s).into_iter().map(|r| s[r].to_owned()).collect::<Vec<_>>();
        assert_eq!(words("if( #1 == (2) ) str 9"), ["if", "( #1 == (2) )", "str", "9"]);
        assert_eq!(words(" a  b "), ["a", "b"]);
    }

    /// 有解不出的字节的剧本不写回。
    #[test]
    fn undecodable_scenes_are_rejected() {
        let mut scene = Scene::new(vec![Record::Message(crate::text::decode(b"A\xfdB", crate::text::Codepage::Cp932))], crate::text::Codepage::Cp932);
        let text = export_text(&scene).unwrap();
        assert!(import_text(&mut scene, &text).is_err());
    }

    #[test]
    fn rejects_duplicate_original_semicolon_and_undecodable_edit() {
        let mut scene = Scene::new(vec![Record::Message("本文".into()), Record::Input], crate::text::Codepage::Cp932);
        assert!(import_text(&mut scene, "◇00000000◇msg◇本文\n◇00000000◇msg◇本文\n◆00000000◆msg◆译文\n").is_err());
        assert!(import_text(&mut scene, "◇00000000◇msg◇本文\n").is_err());
        assert!(import_text(&mut scene, "; 注释\n◇00000000◇msg◇本文\n◆00000000◆msg◆译文\n").is_err());
        assert!(import_text(&mut scene, "◇00000000◇msg◇本文\n◆00000000◆msg◆{\\xFD}\n").is_err());
    }

    #[test]
    fn tails_and_cuts() {
        assert_eq!(split_tail("文\\@"), ("文", "\\@"));
        assert_eq!(split_tail("文\\n"), ("文\\n", ""));
        assert_eq!(split_tail("\\@"), ("", "\\@"));
        let r = |old: &[&str], new: &str| redistribute(old, new).unwrap();
        assert_eq!(r(&["a", "\\nb", "\\nc"], "A\\nB\\nC"), ["A", "\\nB", "\\nC"]);
        assert_eq!(r(&["a\\nx", "\\nb"], "A\\nX\\nB"), ["A\\nX", "\\nB"]);
        // 分界不在 \n 上、或 \n 个数变了：分不回去，报错。
        assert!(redistribute(&["a", "b"], "AB").is_err());
        assert!(redistribute(&["a\\nx", "\\nb"], "A\\nB").is_err());
        // 按译文重建：行数变了，条数跟着变。
        assert_eq!(r(&["a", "\\nb"], "A\\nB\\nC"), ["A", "\\nB", "\\nC"]);
        assert_eq!(r(&["a", "\\nb"], "AB"), ["AB"]);
        assert_eq!(r(&["a"], "A\\nB"), ["A\\nB"]);
    }
}
