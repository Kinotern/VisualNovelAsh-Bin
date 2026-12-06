//! KAG 剧本（`.ks`）里要翻译的内容。标签显示什么照游戏自己的宏（见 [`crate::kag`]）。
//!
//! - 正文：一句话到换页、等点击、清屏、换说话人、改流程为止，中间的标签、注释原样留在文字里（换行写成 `\n`）；`[r]`
//!   后面的换行不给人看，写回时还原。`[漢字'かんじ]`（KAGEX 的注音）是正文的一部分。
//! - 说话人：写到正文层以外的消息层的参数；宏里写死的（`[伊知花 vo=…]`）、变量只给看。
//! - 标题：`*标签|标题` 竖线后面的字。
//! - 其他：显示出来的参数、选项的字。
//!
//! `iscript` 块、宏定义里的不算。写回只换对应的那一段，其余逐字不变。

use std::ops::Range;

use anyhow::{Context, Result};

use crate::kag::{Name, World};

/// 条目的种类。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Kind {
    Name,
    Msg,
    Title,
    Str,
}

impl Kind {
    pub fn tag(self) -> &'static str {
        match self {
            Kind::Name => "name",
            Kind::Msg => "msg",
            Kind::Title => "title",
            Kind::Str => "str",
        }
    }
}

/// 一条。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub kind: Kind,
    pub text: String,
    /// 在整份文本里的位置；写不回去的（标签名）是 None。
    pub span: Option<Range<usize>>,
    /// 接起来的：每个换行的写法，和它前面有几个 `[r]`（括号没闭合接的是 0，文字里留着 `\n`）。
    pub joints: Vec<(usize, String)>,
    /// 若来自标签属性值，记录原文是否带引号（`Some(None)` 为裸值、`Some(Some(b'"' | b'\''))` 为引号内），
    /// 写回时自动补引号或转义冲突引号防破坏标签语法。
    pub(crate) attr: Option<Option<u8>>,
}

/// 一个标签：名字和参数，位置从整份文本算。
#[derive(Debug, Default)]
struct Tag<'a> {
    name: &'a str,
    args: Vec<(&'a str, &'a str, Range<usize>)>,
}

/// 标签内容（不含括号、`@`）。
fn tag(body: &str, base: usize) -> Tag<'_> {
    let b = body.as_bytes();
    let space = |c: u8| matches!(c, b' ' | b'\t');
    let mut at = 0;
    let skip = |at: &mut usize| {
        while b.get(*at).copied().is_some_and(space) {
            *at += 1;
        }
    };
    skip(&mut at);
    let start = at;
    while b.get(at).is_some_and(|&c| !space(c)) {
        at += 1;
    }
    let mut t = Tag { name: body.get(start..at).unwrap_or_default(), args: Vec::new() };
    loop {
        skip(&mut at);
        let start = at;
        while b.get(at).is_some_and(|&c| !space(c) && c != b'=') {
            at += 1;
        }
        if at == start && b.get(at) != Some(&b'=') {
            return t;
        }
        let key = body.get(start..at).unwrap_or_default();
        skip(&mut at);
        if b.get(at) != Some(&b'=') {
            t.args.push((key, "", base + at..base + at));
            continue;
        }
        at += 1;
        skip(&mut at);
        let range = match b.get(at).copied() {
            Some(q @ (b'"' | b'\'')) => {
                let from = at + 1;
                at = from;
                while b.get(at).is_some_and(|&c| c != q) {
                    // 反引号转义后面一个字符。
                    at += if b.get(at) == Some(&b'`') { 2 } else { 1 };
                }
                let to = at.min(b.len());
                at = to + 1;
                from..to
            }
            _ => {
                let from = at;
                while b.get(at).is_some_and(|&c| !space(c)) {
                    at += 1;
                }
                from..at
            }
        };
        t.args.push((key, body.get(range.clone()).unwrap_or_default(), base + range.start..base + range.end));
    }
}

/// 行内 `[…]` 的范围（`[[` 是左括号本身）。照引擎：引号只在参数值的开头算，引号里的 `]` 不算结尾，反引号转义后面一个字符。
fn brackets(line: &str) -> Vec<Range<usize>> {
    let b = line.as_bytes();
    let (mut out, mut at) = (Vec::new(), 0);
    while at < b.len() {
        if b.get(at) != Some(&b'[') {
            at += 1;
            continue;
        }
        if b.get(at + 1) == Some(&b'[') {
            at += 2;
            continue;
        }
        let start = at;
        let mut quote = None;
        // 上一个有内容的字符是 `=`：后面是参数值。
        let mut value = false;
        at += 1;
        while let Some(&c) = b.get(at) {
            match quote {
                Some(_) if c == b'`' => at += 1,
                Some(q) if c == q => quote = None,
                Some(_) => {}
                None if value && matches!(c, b'"' | b'\'') => quote = Some(c),
                None if c == b']' => break,
                None => {}
            }
            value = c == b'=' || (value && matches!(c, b' ' | b'\t'));
            at += 1;
        }
        if at >= b.len() {
            return out;
        }
        at += 1;
        out.push(start..at);
    }
    out
}

/// KAGEX 的行内注音 `[漢字'かんじ]`：是正文，不是标签。
fn ruby(line: &str, r: &Range<usize>) -> bool {
    let word = line.get(r.start + 1..r.end - 1).unwrap_or_default();
    word.split(['"', '=']).next().is_some_and(|w| w.len() == word.len() && w.find('\'').is_some_and(|n| n > 0))
}

/// 行内的标签（不含注音）。
fn tags_in(line: &str) -> Vec<Range<usize>> {
    brackets(line).into_iter().filter(|r| !ruby(line, r)).collect()
}

/// 剧本里的一样东西（给 IR、移植数据用）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Item<'a> {
    Comment(&'a str),
    /// 标签和竖线后面的标题。
    Label {
        name: &'a str,
        title: Option<&'a str>,
    },
    /// `[…]`、`@…` 和参数。
    Tag {
        name: &'a str,
        args: Vec<(&'a str, &'a str)>,
    },
    Text(&'a str),
    /// `iscript` 块的内容。
    Script(&'a str),
}

/// 按先后列出全部内容和位置（字节）。
pub fn items(text: &str) -> Vec<(Range<usize>, Item<'_>)> {
    let mut out = Vec::new();
    let mut at = 0;
    // `iscript` 块从哪里开始。
    let mut script: Option<usize> = None;
    for full in text.split_inclusive('\n') {
        let start = at;
        at += full.len();
        let line = full.trim_end_matches(['\n', '\r']);
        let body = line.trim_start_matches('\t');
        let base = start + (line.len() - body.len());
        let end = base + body.len();
        if let Some(from) = script {
            let name = body.trim_start_matches(['@', '[']).trim_end().trim_end_matches(']');
            if body.starts_with(['@', '[']) && name.eq_ignore_ascii_case("endscript") {
                script = None;
                out.push((from..start, Item::Script(text.get(from..start).unwrap_or_default())));
                out.push((base..end, Item::Tag { name, args: Vec::new() }));
            }
            continue;
        }
        let mut opened = false;
        match body.chars().next() {
            None => {}
            Some(';') => out.push((base..end, Item::Comment(body.get(1..).unwrap_or_default()))),
            Some('*') => {
                let (name, title) = body.split_once('|').map_or((body, None), |(n, t)| (n, Some(t)));
                out.push((base..end, Item::Label { name: name.trim_end(), title }));
            }
            Some('@') => {
                let t = tag(body.get(1..).unwrap_or_default(), base + 1);
                opened = t.name.eq_ignore_ascii_case("iscript");
                out.push((base..end, Item::Tag { name: t.name, args: t.args.into_iter().map(|(k, v, _)| (k, v)).collect() }));
            }
            Some(_) => {
                let mut pos = 0;
                for r in tags_in(body) {
                    if r.start > pos {
                        out.push((base + pos..base + r.start, Item::Text(body.get(pos..r.start).unwrap_or_default())));
                    }
                    pos = r.end;
                    let t = tag(body.get(r.start + 1..r.end - 1).unwrap_or_default(), base + r.start + 1);
                    opened |= t.name.eq_ignore_ascii_case("iscript");
                    out.push((base + r.start..base + r.end, Item::Tag { name: t.name, args: t.args.into_iter().map(|(k, v, _)| (k, v)).collect() }));
                }
                if pos < body.len() {
                    out.push((base + pos..end, Item::Text(body.get(pos..).unwrap_or_default())));
                }
            }
        }
        if opened {
            script = Some(at);
        }
    }
    if let Some(from) = script {
        out.push((from..at, Item::Script(text.get(from..).unwrap_or_default())));
    }
    out
}

/// 第一个没有闭合的 `[` 在第几行（从 1 数）：KAGParser 读到这里报错（标签到行尾没有 `]`），这份不是能执行的剧本
/// （样本里是给脚本读的数据文件叫了 `.ks`）。`[[`、注音不算。
pub fn unclosed(text: &str) -> Option<usize> {
    items(text).into_iter().find_map(|(range, item)| {
        let Item::Text(t) = item else { return None };
        let mut rest = t;
        while let Some(i) = rest.find('[') {
            let tail = &rest[i..];
            if let Some(after) = tail.strip_prefix("[[") {
                rest = after;
                continue;
            }
            match tail.find(']') {
                Some(end) => rest = &tail[end + 1..],
                None => return Some(row(text, range.start)),
            }
        }
        None
    })
}

/// 正在接的一句话。
#[derive(Default)]
struct Open {
    /// 在条目里的序号。
    at: Option<usize>,
    /// 上一段字后面的给人看的参数：后面还有字就是这句话里面的。
    held: Vec<Entry>,
}

impl Open {
    fn close(&mut self, out: &mut Vec<Entry>) {
        self.at = None;
        out.append(&mut self.held);
    }
}

/// 分开的标签：两边不会同时显示。
const BRANCH: [&str; 6] = ["if", "elsif", "else", "endif", "ignore", "endignore"];

/// 一份剧本的全部条目，按出现的先后。
pub fn entries(text: &str, world: &World) -> Result<Vec<Entry>> {
    let mut out: Vec<Entry> = Vec::new();
    let mut open = Open::default();
    let mut name: Option<Entry> = None;
    // 在宏的定义里、在选项里、执行不到（给脚本逐行读的数据）。
    let (mut macros, mut link, mut data) = (0usize, false, false);
    for (range, item) in items(text) {
        match item {
            Item::Tag { name: tag, args } => {
                let lower = tag.to_lowercase();
                match lower.as_str() {
                    "macro" => macros += 1,
                    "endmacro" => macros = macros.saturating_sub(1),
                    _ => {}
                }
                if macros > 0 || matches!(lower.as_str(), "macro" | "endmacro") {
                    open.close(&mut out);
                    continue;
                }
                if BRANCH.contains(&lower.as_str()) {
                    open.close(&mut out);
                    continue;
                }
                if lower == "link" || lower == "endlink" {
                    open.close(&mut out);
                    link = lower == "link";
                }
                let shows = world.shows(&lower, &args).with_context(|| trf!("第 {} 行的 {tag}", "{tag} on line {}", row(text, range.start)))?;
                let value = |key: &str| args.iter().find(|a| a.0 == key).map(|a| a.1).filter(|v| !v.is_empty());
                let entry = |kind: Kind, v: &str| {
                    let from = offset(text, v);
                    // 写成式子、参数的不是字。
                    let span = (!v.starts_with(['&', '%'])).then(|| from..from + v.len());
                    let quote = from.checked_sub(1).and_then(|i| text.as_bytes().get(i).copied()).filter(|&c| matches!(c, b'"' | b'\''));
                    Entry { kind, text: v.to_owned(), span, joints: Vec::new(), attr: Some(quote) }
                };
                match &shows.name {
                    Some(Name::Arg(a)) => {
                        if let Some(v) = value(a) {
                            open.close(&mut out);
                            name = Some(entry(Kind::Name, v));
                        }
                    }
                    Some(Name::Fixed(v)) => {
                        open.close(&mut out);
                        name = Some(Entry { kind: Kind::Name, text: v.clone(), span: None, joints: Vec::new(), attr: None });
                    }
                    None => {}
                }
                if shows.stops {
                    open.close(&mut out);
                }
                data |= shows.jumps;
                for e in shows
                    .texts
                    .iter()
                    .filter_map(|a| value(a))
                    .map(|v| entry(Kind::Str, v))
                    .filter(|e| e.span.is_some() && e.text.contains(char::is_alphabetic))
                {
                    if open.at.is_some() { open.held.push(e) } else { out.push(e) }
                }
            }
            _ if macros > 0 => {}
            Item::Comment(_) => {}
            Item::Script(_) => open.close(&mut out),
            Item::Label { title, .. } => {
                open.close(&mut out);
                data = false;
                if let Some(t) = title.filter(|t| !t.is_empty() && !t.starts_with('&')) {
                    let from = offset(text, t);
                    out.push(Entry { kind: Kind::Title, text: t.to_owned(), span: Some(from..from + t.len()), joints: Vec::new(), attr: None });
                }
            }
            Item::Text(t) if link => {
                if !t.trim().is_empty() {
                    out.push(Entry { kind: Kind::Str, text: t.to_owned(), span: Some(range), joints: Vec::new(), attr: None });
                }
            }
            Item::Text(t) if t.trim().is_empty() => {}
            Item::Text(_) if data && text.get(..range.start).unwrap_or_default().trim_end_matches('\t').ends_with('\n') && open.at.is_some() => {
                open.close(&mut out);
                out.push(Entry {
                    kind: Kind::Msg,
                    text: text.get(range.clone()).unwrap_or_default().to_owned(),
                    span: Some(range),
                    joints: Vec::new(),
                    attr: None,
                });
                open.at = Some(out.len() - 1);
            }
            Item::Text(t) => match open.at.and_then(|k| out.get_mut(k)) {
                Some(e) => {
                    open.held.clear();
                    e.join(text, range, t);
                }
                None => {
                    out.extend(name.take());
                    out.push(Entry { kind: Kind::Msg, text: t.to_owned(), span: Some(range), joints: Vec::new(), attr: None });
                    open.at = Some(out.len() - 1);
                }
            },
        }
    }
    open.close(&mut out);
    Ok(out)
}

/// 第几行（从 1 数）。
fn row(text: &str, at: usize) -> usize {
    text.get(..at).unwrap_or_default().matches('\n').count() + 1
}

/// 一段在整份文本里的位置。
fn offset(text: &str, part: &str) -> usize {
    (part.as_ptr() as usize).wrapping_sub(text.as_ptr() as usize)
}

impl Entry {
    /// 同一句话的下一段。
    fn join(&mut self, text: &str, range: Range<usize>, t: &str) {
        let Some(old) = self.span.clone() else { return };
        let gap = text.get(old.end..range.start).unwrap_or_default();
        let (tags, rest) = gap.split_at(gap.find(['\r', '\n']).unwrap_or(gap.len()));
        let only_breaks = !tags.is_empty() && {
            let list = tags_in(tags);
            list.iter().map(Range::len).sum::<usize>() == tags.len() && list.iter().all(|r| is_break(tags, r))
        };
        if only_breaks && !rest.is_empty() && rest.trim().is_empty() && rest.matches('\n').count() == 1 {
            // `[r]` 后面的换行不给人看。
            self.text.push_str(tags);
            self.joints.push((breaks(&self.text).len(), rest.to_owned()));
        } else {
            if !rest.is_empty() {
                self.joints.push((0, if gap.contains("\r\n") { "\r\n" } else { "\n" }.to_owned()));
            }
            self.text.push_str(&gap.replace("\r\n", "\n"));
        }
        self.text.push_str(t);
        self.span = Some(old.start..range.end);
    }
}

fn is_break(line: &str, r: &Range<usize>) -> bool {
    line.get(r.start + 1..r.end - 1).is_some_and(|t| t.trim().eq_ignore_ascii_case("r"))
}

/// 每个 `[r]` 的结尾。
fn breaks(s: &str) -> Vec<usize> {
    s.split_inclusive('\n')
        .scan(0, |at, line| {
            let base = *at;
            *at += line.len();
            Some(tags_in(line).into_iter().filter(|r| is_break(line, r)).map(move |r| base + r.end).collect::<Vec<_>>())
        })
        .flatten()
        .collect()
}

impl Entry {
    /// 译文写进剧本里的样子：还原 `[r]` 后面的换行；标签属性值遇空白、括号、引号或 `&`/`%` 前缀时自动加引号或转义防破坏语法。
    pub fn source(&self, new: &str) -> String {
        if let Some(quote) = self.attr {
            if new == self.text {
                return new.to_owned();
            }
            // 标签属性不能含裸换行，先折成空格防止破坏 `@tag` 行语法。
            let clean = new.replace("\r\n", " ").replace(['\r', '\n'], " ");
            let escape_for = |s: &str, q: char| {
                let mut out = String::with_capacity(s.len() + 4);
                for c in s.chars() {
                    if c == '`' || c == q {
                        out.push('`');
                    }
                    out.push(c);
                }
                out
            };
            return match quote {
                Some(q) => {
                    let qc = q as char;
                    if clean.contains(qc) || clean.contains('`') { escape_for(&clean, qc) } else { clean }
                }
                None => {
                    let needs_quote = clean.is_empty()
                        || clean.starts_with(['&', '%'])
                        || clean.chars().any(|c| c.is_whitespace() || matches!(c, ']' | '[' | '"' | '\'' | '`' | '='));
                    if !needs_quote {
                        clean
                    } else if !clean.contains('"') {
                        format!("\"{}\"", escape_for(&clean, '"'))
                    } else if !clean.contains('\'') {
                        format!("'{}'", escape_for(&clean, '\''))
                    } else {
                        format!("\"{}\"", escape_for(&clean, '"'))
                    }
                }
            };
        }
        if self.joints.is_empty() {
            return new.to_owned();
        }
        let mut out = String::with_capacity(new.len() + 8);
        let mut at = 0;
        for (n, end) in breaks(new).into_iter().enumerate() {
            out.push_str(new.get(at..end).unwrap_or_default());
            at = end;
            // 原文的这个 `[r]` 后面换行。
            if end < new.len()
                && let Some(j) = self.joints.iter().find(|j| j.0 == n + 1)
            {
                out.push_str(&j.1);
            }
        }
        out.push_str(new.get(at..).unwrap_or_default());
        let plain = self.joints.iter().find(|j| j.0 == 0).map(|j| j.1.as_str());
        match plain {
            // 换行照原文的写法。
            Some(nl) => out.replace("\r\n", "\n").replace('\n', nl),
            None => out,
        }
    }
}

/// 把改动换进去：(位置, 新文字)。
pub fn apply(text: &str, changes: &[(Range<usize>, String)]) -> String {
    let mut sorted: Vec<&(Range<usize>, String)> = changes.iter().collect();
    sorted.sort_by_key(|c| c.0.start);
    let mut out = String::with_capacity(text.len());
    let mut at = 0;
    for (r, new) in sorted {
        if r.start < at || r.start > r.end || r.end > text.len() {
            continue;
        }
        out.push_str(text.get(at..r.start).unwrap_or_default());
        out.push_str(new);
        at = r.end;
    }
    out.push_str(text.get(at..).unwrap_or_default());
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const MACROS: &str = "@macro name=mmsg\n@p\n@jump target=%target\n@endmacro\n@macro name=nm\n@current layer=message1\n@ch text=%t\n@current layer=message0\n@endmacro\n@macro name=np\n@p\n@cm\n@endmacro\n@macro name=伊知花\n@nm t=伊知花\n@endmacro\n@macro name=nm_名前\n@current layer=message1\n@emb exp=\"sf.名前\"\n@current layer=message0\n@endmacro\n@macro name=over\n[ch text=%txt1][r][ch text=%txt2]\n@endmacro\n@macro name=exlink\n[link target=%target][ch text=%txt][endlink]\n@endmacro\n@macro name=chr\n@eval exp=\"show(mp.name)\"\n@endmacro\n@macro name=c\n[l][er]\n@endmacro\n";

    fn world() -> World {
        let mut w = World::default();
        w.add_tjs("a.tjs", "function show(n) { layers[n].visible = true; }");
        w.add_ks("macro.ks", MACROS);
        w.finish().unwrap();
        w
    }

    fn list(t: &str) -> Vec<Entry> {
        let v = entries(t, &world()).unwrap_or_else(|e| panic!("{e:#}"));
        // 没改的写回来和原文一样。
        for e in &v {
            if let Some(s) = &e.span {
                assert_eq!(e.source(&e.text), t[s.clone()]);
            }
        }
        v
    }

    fn shown(v: &[Entry]) -> Vec<(&'static str, &str, bool)> {
        v.iter().map(|e| (e.kind.tag(), e.text.as_str(), e.span.is_some())).collect()
    }

    #[test]
    fn finds_what_to_translate() {
        let t = "\t; 注释 日本語\n*p0|朝の教室\n@bg storage=\"背景\" text=x\n@nm t=\"綾\" s=aya_1\n「迷惑[r]ですか？」[np]\n\n[伊知花 vo=vo7]\nニャン[c]\n猫だ。[c]\n@nm_名前\n「いや」[np]\n[link target=*a hint='案内']はい[endlink][r]\n[iscript]\nvar s = \"日本語\";\n[endscript]\n@macro name=文字\n本文ではない\n@endmacro\n[[括弧]と文字\n[wait time=100]\n";
        assert_eq!(
            shown(&list(t)),
            [
                ("title", "朝の教室", true),
                ("name", "綾", true),
                ("msg", "「迷惑[r]ですか？」", true),
                ("name", "伊知花", false),
                ("msg", "ニャン", true),
                ("msg", "猫だ。", true),
                ("name", "{sf.名前}", false),
                ("msg", "「いや」", true),
                ("str", "案内", true),
                ("str", "はい", true),
                ("msg", "[[括弧]と文字", true),
            ]
        );
    }

    /// 一句话到换页、等点击为止；译文写回时换行照原来的样子。
    #[test]
    fn one_line_is_one_entry() {
        let t = "*p2|\r\n『[３次元'リアル]に[r]\r\n\t降臨する』――[r]\r\nそれは[r]本来。[np]\r\n\r\n[百合'ゆり]の花。[np]\r\n次の行[l]\r\n別の行\r\n\r\n@nm t=\"綾\"\r\n「うん、[wait time=1]\r\n;注\r\n@chr name=莉瑠\r\nって」[np]\r\n終わり[if exp=x]甲[else]乙[endif][np]\r\n";
        let v = list(t);
        assert_eq!(
            shown(&v),
            [
                ("msg", "『[３次元'リアル]に[r]降臨する』――[r]それは[r]本来。", true),
                ("msg", "[百合'ゆり]の花。", true),
                ("msg", "次の行", true),
                ("msg", "別の行", true),
                ("name", "綾", true),
                ("msg", "「うん、[wait time=1]\n;注\n@chr name=莉瑠\nって」", true),
                ("msg", "終わり", true),
                ("msg", "甲", true),
                ("msg", "乙", true),
            ]
        );
        // 原文第一、二个 `[r]` 后面换行，第三个不换；少了的不补。
        assert_eq!(v[0].source("一[r]二[r]三[r]四"), "一[r]\r\n\t二[r]\r\n三[r]四");
        assert_eq!(v[0].source("一"), "一");
        assert_eq!(v[5].source("「嗯\n;注\n说」"), "「嗯\r\n;注\r\n说」");
        // 引号只在参数值的开头算。
        assert_eq!(list("[a b=']' c]文[r'x]字[np]\n")[0].text, "文[r'x]字");
        let v = list("「あ[ruby text=\"じ\"]字」[np]\n");
        assert_eq!((v.len(), v[0].text.as_str()), (1, "「あ[ruby text=\"じ\"]字」"));
    }

    /// 演出标签的名字不是说话人；给人看的参数都列出来。
    #[test]
    fn arguments_follow_the_macros() {
        let t = "@chr name=莉瑠\n*p1|\n地の文だ。[np]\n\n@nm t=\"？？？\" rt=\"聖良\"\n「一」[np]\n\n@nm t=\"莉瑠\"\n@over txt1=\"「三」\" txt2=\"「四」\"\n[np]\n[font face=\"ＭＳ ゴシック\"]\n地の文。[np]\n@exlink txt=\"外出し\"\n@nm t=&f.x\n「五」[np]\n";
        assert_eq!(
            shown(&list(t)),
            [
                ("msg", "地の文だ。", true),
                ("name", "？？？", true),
                ("msg", "「一」", true),
                ("str", "「三」", true),
                ("str", "「四」", true),
                ("name", "莉瑠", true),
                ("msg", "地の文。", true),
                ("str", "外出し", true),
                ("name", "&f.x", false),
                ("msg", "「五」", true),
            ]
        );
    }

    /// 宏里已经跳走的：后面到标号为止一行一条。
    #[test]
    fn data_lines_are_separate() {
        let t = "@mmsg target=*a\n「一[r]二」\n「三」\n*a|\n四\n五[np]\n";
        assert_eq!(shown(&list(t)), [("msg", "「一[r]二」", true), ("msg", "「三」", true), ("msg", "四\n五", true)]);
    }

    #[test]
    fn unclosed_brackets() {
        assert_eq!(unclosed("a[r]b[[c[字'じ]\n; [x\n@x a=[\n"), None);
        assert_eq!(unclosed("一\n(const) [\n void,\n"), Some(2));
    }

    #[test]
    fn writes_back_in_place() {
        let t = "@nm t=\"綾\" s=aya_1\n「迷惑」[np]\n*p0|朝の\n[link hint='はい']次[endlink]\n";
        let v = list(t);
        assert_eq!(apply(t, &[]), t);
        let changes: Vec<_> = v.iter().filter_map(|e| Some((e.span.clone()?, format!("<{}>", e.text)))).collect();
        assert_eq!(apply(t, &changes), "@nm t=\"<綾>\" s=aya_1\n<「迷惑」>[np]\n*p0|<朝の>\n[link hint='<はい>']<次>[endlink]\n");
        // 截断、没闭合的不出错。
        for n in 0..t.len() {
            if t.is_char_boundary(n) {
                list(&t[..n]);
            }
        }
        list("[a b=\"`");
        list("@");
        // 未加引号的属性写回含空白/括号/引号/表达式前缀时自动补引号并转义；已加引号的冲突引号自动转义。
        let raw = "@nm t=綾\n「一」[np]\n[nm t=\"花\"]\n「二」[np]\n";
        let es = list(raw);
        assert_eq!(es[0].source("綾"), "綾");
        assert_eq!(es[0].source("Alice Smith"), "\"Alice Smith\"");
        assert_eq!(es[0].source("Alice [1]"), "\"Alice [1]\"");
        assert_eq!(es[0].source("&var"), "\"&var\"");
        assert_eq!(es[2].source("花 \"A\""), "花 `\"A`\"");
        let patched = apply(raw, &[(es[0].span.clone().unwrap(), es[0].source("Alice [1]")), (es[2].span.clone().unwrap(), es[2].source("花 \"A\""))]);
        assert!(patched.contains("@nm t=\"Alice [1]\""));
        assert!(patched.contains("[nm t=\"花 `\"A`\"\"]"));
    }
}
