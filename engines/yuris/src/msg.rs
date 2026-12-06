//! 翻译文本（◇◆ 双行格式）：一个脚本一个文本，按脚本里的顺序一条一条列出。
//!
//! ```text
//! // format = 2, encoding = cp932
//! // \n 换行  \c 等点击  \p 翻页 …
//! ◇00000000◇name◇ユリナ                 ◆00000000◆name◆尤莉娜
//! ◇00000001◇msg◇「おはよう\nございます」  ◆00000001◆msg◆译文
//! // GOSUB ES.SEL.SET
//! ◇00000002◇str◇はい                    ◆00000002◆str◆译文
//! ```
//!
//! | 种类 | 脚本里的写法 | 取哪一段 |
//! |---|---|---|
//! | `msg` | 连着的 `WORD`（正文）和 `_`（插进正文的式子） | 整句；`_` 插进来的控制符写成 `\n` `\c` `\p` `\xHH`（见 [`crate::chars`]），别的式子写成 `{1}` `{2}`……（开头的注释说明各是什么），都可以移动、增减 |
//! | `name` | 正文开头的说话人：框架里定义了的 `名字` + 标记（`「` 等） | 名字（标记不动） |
//! | `str` | 其余指令参数里给人看的字符串（[`Class::Text`]） | 引号里的 |
//! | `raw` | 看不出用途的字符串（[`Class::Unknown`]） | 引号里的；改了才写，没改的保持原来的字节（换编码时也是） |
//!
//! - 文件名、标签、内部用的名字（[`Class::Keep`]）不列，换编码时字节不变。
//! - 一句话分几段显示的（框架的 `es.TX.APN.SET` 不让自动翻页，停一下换表情、换语音，再接着写）是一条，段之间是停下的 `\c`；
//!   回注时照 `\c` 分回各段。
//! - 正文自己的反斜杠正好会读成控制符的写成两个。整句只有控制符的不列（编号照样占着）。
//! - 第一段的 `// format =` 行写明格式和读取编码，缺了、不对就报错（重新导出）。
//! - ◇ 行是原文，必须和脚本里的一样；◆ 行是译文；没写 ◆ 行的条目保持原文。别的行只能是空行和 `//` 注释。
//! - 增减了指令时跳转、标签（`ysl.ybn`）跟着调整。
//! - 字符串里不能有括它的那种引号（字符串到它就结束了）。

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt::Write as _;

use anyhow::{Context, Result, bail, ensure};
use vnab_core::control::Piece;
use vnab_core::encoding::{self, Codepage};

use crate::asm::{self, Assembled, Env};
use crate::chars::{self, CODES};
use crate::eris::{self, Eris};
use crate::expr;
use crate::flow::{Class, Flow};
use crate::script::Script;
use crate::tables::Commands;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Name,
    Msg,
    Str,
    /// 看不出用途的字符串。
    Raw,
}

impl Kind {
    pub fn tag(self) -> &'static str {
        match self {
            Kind::Name => "name",
            Kind::Msg => "msg",
            Kind::Str => "str",
            Kind::Raw => "raw",
        }
    }
}

/// 一条要翻译的文字在哪。
#[derive(Debug, Clone, PartialEq, Eq)]
enum Place {
    /// 第几句话（[`Run`] 的序号）。
    Run(usize),
    /// （参数序号, 表达式里第几个字符串）。
    Arg(usize, usize),
}

/// 一条。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub kind: Kind,
    pub text: String,
    /// `str`：在哪条指令里。
    pub context: String,
    place: Place,
}

/// 一句话：连着的 WORD 和 `_`。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Run {
    pub first: usize,
    /// 不含。
    pub end: usize,
    /// 正文（`_` 换成 `{n}`）。
    pub text: String,
    /// 正文里说话人的范围，和后面的话从哪开始。
    pub speaker: Option<(std::ops::Range<usize>, usize)>,
}

impl Run {
    /// 说话人（没有是空的）。
    pub fn name(&self) -> &str {
        self.speaker.as_ref().and_then(|(r, _)| self.text.get(r.clone())).unwrap_or_default()
    }

    /// 去掉说话人的正文。
    pub fn body(&self) -> &str {
        self.speaker.as_ref().and_then(|(_, n)| self.text.get(*n..)).unwrap_or(&self.text)
    }
}

/// 取文本用到的游戏数据。
#[derive(Clone, Copy)]
pub struct Cx<'a> {
    pub commands: &'a Commands,
    pub eris: &'a Eris,
    /// 字符串的去向。
    pub flow: &'a Flow,
    /// 脚本编号（[`Flow`] 里的）。
    pub id: u32,
    pub cp: Codepage,
    /// 字符表的变量编号。
    pub chars: u16,
}

/// 正文里的字面 `{数字` 写成 `{\x7B}数字`，免得和 `{n}` 混。
fn escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut it = s.chars().peekable();
    while let Some(c) = it.next() {
        if c == '{' && it.peek().is_some_and(char::is_ascii_digit) {
            out.push_str(r"{\x7B}");
        } else {
            out.push(c);
        }
    }
    out
}

/// 文字接在后面（相邻的文字合成一段）。
fn push(pieces: &mut Vec<Piece>, text: &str) {
    match pieces.last_mut() {
        Some(Piece::Text(t)) => t.push_str(text),
        _ => pieces.push(Piece::Text(text.to_owned())),
    }
}

/// 一句话的写法。
fn join(pieces: &[Piece]) -> String {
    let one = |p: &Piece| match p {
        Piece::Text(t) => CODES.escape(t),
        Piece::Code(b) => CODES.show(b),
    };
    pieces.iter().map(one).collect()
}

/// 文件头里写格式的那一行。
const FORMAT: &str = "//! format = 2, encoding = ";

fn legend() -> &'static str {
    tr!(
        "//! \\n 换行  \\c 等点击  \\p 翻页  \\t 制表符  \\xHH 其他字符",
        "//! \\n line break  \\c wait for a click  \\p new page  \\t tab  \\xHH other character"
    )
}

/// 文本开头写的读取编码；没有格式行（旧版本导出的、被删掉了）就报错。
pub fn encoding_of(text: &str) -> Result<Codepage> {
    let line = text.lines().find_map(|l| l.trim_start_matches('\u{FEFF}').strip_prefix(FORMAT));
    Codepage::parse(
        line.with_context(|| {
            trf!(
                "没有“{FORMAT}…”这一行（旧版本导出的，或者被删了），请重新导出",
                "there is no \"{FORMAT}...\" line (exported by an older version, or removed); export the text again"
            )
        })?
        .trim(),
    )
}

/// 有没有字（不算控制符和插入项）。
fn has_words(text: &str) -> bool {
    CODES.split(text).iter().any(|p| {
        let Piece::Text(t) = p else { return false };
        let mut rest = t.as_str();
        while let Some(c) = rest.chars().next() {
            let skip = match c {
                '{' if rest.get(1..2).is_some_and(|d| d.bytes().all(|b| b.is_ascii_digit())) => rest.find('}').map(|e| e + 1),
                c if c.is_whitespace() => Some(c.len_utf8()),
                _ => None,
            };
            match skip {
                Some(n) => rest = rest.get(n..).unwrap_or_default(),
                None => return true,
            }
        }
        false
    })
}

/// 一个脚本里 `_` 的式子 → 编号（出现的先后），连同首次出现的指令序号与标志。
fn insertions_with_sites(s: &Script, cx: &Cx<'_>) -> Vec<(String, usize, u16)> {
    let mut out: Vec<(String, usize, u16)> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    for (idx, i, _, args) in s.each() {
        if let ([a], Some("_")) = (args, cx.commands.name(i.op))
            && let Some(v) = s.value(a)
        {
            let t = expr::to_text(v, cx.cp);
            if seen.insert(t.clone()) {
                out.push((t, idx, i.flags));
            }
        }
    }
    out
}

/// 一个脚本里 `_` 的式子 → 编号（出现的先后）。
pub fn insertions(s: &Script, cx: &Cx<'_>) -> Vec<String> {
    insertions_with_sites(s, cx).into_iter().map(|(t, ..)| t).collect()
}

/// 可能从别处跳来的指令：标签、跳转目标。
fn targets(s: &Script, cx: &Cx<'_>, entry_points: &[u32]) -> HashSet<usize> {
    let mut out: HashSet<usize> = entry_points.iter().map(|&i| i as usize).collect();
    for (_, i, _, args) in s.each() {
        let name = cx.commands.name(i.op).unwrap_or_default();
        out.extend(args.iter().enumerate().filter(|(k, a)| asm::is_jump(name, *k, a)).map(|(_, a)| a.len as usize));
    }
    out
}

/// 全部句子（复用预计算好的插入式子表和跳转目标集合）。
fn runs_with(s: &Script, cx: &Cx<'_>, table: &[String], targets: &HashSet<usize>) -> Vec<Run> {
    let table_idx: HashMap<&str, usize> = table.iter().enumerate().map(|(k, t)| (t.as_str(), k)).collect();
    let mut out: Vec<Run> = Vec::new();
    // 正在接的一句：第一条指令、末尾、各段。
    let mut open: Option<(usize, usize, Vec<Piece>)> = None;
    let close = |open: &mut Option<(usize, usize, Vec<Piece>)>, out: &mut Vec<Run>| {
        if let Some((first, end, pieces)) = open.take() {
            let text = join(&pieces);
            out.push(Run { first, end, speaker: cx.eris.speaker(&text), text });
        }
    };
    for (n, i, _, args) in s.each() {
        if targets.contains(&n) {
            close(&mut open, &mut out);
        }
        let piece = match (cx.commands.name(i.op), args) {
            (Some("WORD"), [a]) => s.value(a).map(|v| Piece::Text(escape(&expr::one_line(&encoding::decode(v, cx.cp))))),
            (Some("_"), [a]) => s.value(a).and_then(|v| {
                let t = expr::to_text(v, cx.cp);
                match chars::constant(&t, cx.chars) {
                    Some(b) => Some(Piece::Code(b)),
                    None => table_idx.get(t.as_str()).map(|&k| Piece::Text(format!("{{{}}}", k + 1))),
                }
            }),
            _ => None,
        };
        let Some(piece) = piece else {
            close(&mut open, &mut out);
            continue;
        };
        let (_, end, pieces) = open.get_or_insert_with(|| (n, n, Vec::new()));
        match piece {
            Piece::Text(t) => push(pieces, &t),
            code => pieces.push(code),
        }
        *end = n + 1;
    }
    close(&mut open, &mut out);
    out
}

/// 全部句子。跳转目标、标签所在的指令总是另起一句。
pub fn runs(s: &Script, cx: &Cx<'_>, entry_points: &[u32]) -> Vec<Run> {
    let table = insertions(s, cx);
    let targets = targets(s, cx, entry_points);
    runs_with(s, cx, &table, &targets)
}

/// 一次扫描同时计算句子列表和 `_` 插入式子表（供 `port::convert` 避免重复扫描）。
pub(crate) fn runs_and_insertions(s: &Script, cx: &Cx<'_>, entry_points: &[u32]) -> (Vec<Run>, Vec<String>) {
    let table = insertions(s, cx);
    let targets = targets(s, cx, entry_points);
    let runs = runs_with(s, cx, &table, &targets);
    (runs, table)
}

fn entries_with(s: &Script, cx: &Cx<'_>, runs: &[Run]) -> Result<Vec<Entry>> {
    let mut by_inst: HashMap<usize, usize> = runs.iter().enumerate().map(|(k, r)| (r.first, k)).collect();
    let mut out = Vec::new();
    for (n, i, first, args) in s.each() {
        if let Some(k) = by_inst.remove(&n)
            && let Some(r) = runs.get(k)
        {
            if r.speaker.is_some() {
                out.push(Entry { kind: Kind::Name, text: r.name().to_owned(), context: String::new(), place: Place::Run(k) });
            }
            if !r.body().trim().is_empty() {
                out.push(Entry { kind: Kind::Msg, text: r.body().to_owned(), context: String::new(), place: Place::Run(k) });
            }
        }
        let name = cx.commands.name(i.op).unwrap_or_default();
        if matches!(name, "WORD" | "_") {
            continue;
        }
        for (k, a) in args.iter().enumerate().filter(|(k, a)| asm::has_data(name, *k, a)) {
            let v = s.value(a).with_context(|| trf!("第 {n} 条指令（{name}）的参数数据越界", "argument data of instruction {n} ({name}) is out of range"))?;
            for (m, inner) in expr::strings(v).into_iter().enumerate() {
                let kind = match cx.flow.class(cx.id, first + k, m) {
                    Class::Keep => continue,
                    Class::Text => Kind::Str,
                    Class::Unknown => Kind::Raw,
                };
                let text = expr::one_line(&encoding::decode(inner, cx.cp));
                if text.trim().is_empty() {
                    continue;
                }
                let label = eris::call(s, cx.commands, i.op, args, cx.cp)?.map(|c| c.label).unwrap_or_default();
                let context = if label.is_empty() { name.to_owned() } else { format!("{name} {label}") };
                out.push(Entry { kind, text, context, place: Place::Arg(first + k, m) });
            }
        }
    }
    Ok(out)
}

/// 全部要翻译的文字，按出现的顺序。
pub fn entries(s: &Script, cx: &Cx<'_>, entry_points: &[u32]) -> Result<Vec<Entry>> {
    let all = runs(s, cx, entry_points);
    entries_with(s, cx, &all)
}

/// 一句话分几段显示的：各段（和中间的控制符）在 [`entries`] 里的序号，第一个是开头那段。
///
/// 照框架（ERIS 的 es_text）：`es.TX.APN.SET` 不是 0 时，这一行（到 `RETURNCODE`）完了不自动翻页，后面接着写在同一页，
/// 完了（`es.TX.Final`）清回 0。只按指令流认：这一行是“一段字、一个控制符”，`es.TX.APN.SET` 的实参是不为 0 的常量，从它到下一段字
/// 之间没有跳转、标签、别的正文，也没有会显示正文（或不知道会不会）的调用；后一段没有另外的说话人。有一样不符就不合并。
fn chains_with(s: &Script, cx: &Cx<'_>, runs: &[Run], found: &[Entry], targets: &HashSet<usize>) -> Result<Vec<Vec<usize>>> {
    let rows: Vec<(&str, Option<eris::Call>)> = s
        .each()
        .map(|(_, i, _, args)| Ok((cx.commands.name(i.op).unwrap_or_default(), eris::call(s, cx.commands, i.op, args, cx.cp)?)))
        .collect::<Result<_>>()?;
    let run_at: HashMap<usize, usize> = runs.iter().enumerate().map(|(k, r)| (r.first, k)).collect();
    // 预索引每个 `Run` 对应的条目数和首个 `Kind::Msg` 序号，O(E) 替代 O(A·E) 线性扫描。
    let mut run_msg: Vec<Option<usize>> = vec![None; runs.len()];
    let mut run_count: Vec<u8> = vec![0; runs.len()];
    for (idx, e) in found.iter().enumerate() {
        if let Place::Run(k) = e.place
            && k < runs.len()
        {
            run_count[k] = run_count[k].saturating_add(1);
            if e.kind == Kind::Msg && run_msg[k].is_none() {
                run_msg[k] = Some(idx);
            }
        }
    }
    // 一段正文的条目；有说话人的、没有条目的是 None。
    let entry = |k: usize| -> Option<usize> { if run_count.get(k) == Some(&1) { run_msg.get(k).copied().flatten() } else { None } };
    // 会打断的指令。
    let breaks = |n: usize, name: &str, call: &Option<eris::Call>| {
        targets.contains(&n)
            || matches!(name, "GO" | "RETURN" | "RETURNBREAK" | "END" | "IF" | "ELSE" | "IFBLEND" | "IFEND" | "IFBREAK" | "IFCONTINUE" | "TASK")
            || name.starts_with("LOOP")
            || (name == "GOSUB" && call.as_ref().is_none_or(|c| cx.flow.speaks(&c.label) != Some(false)))
    };
    let mut out: Vec<Vec<usize>> = Vec::new();
    for (n, (_, call)) in rows.iter().enumerate() {
        let on = call.as_ref().is_some_and(|c| c.label.eq_ignore_ascii_case("es.TX.APN.SET") && c.pint(1).is_some_and(|v| v != 0));
        if !on {
            continue;
        }
        // 往前到上一个 RETURNCODE：这一行的各段。
        let mut line: Vec<usize> = Vec::new();
        let mut straight = true;
        for (k, (name, call)) in rows.iter().enumerate().take(n).rev() {
            if *name == "RETURNCODE" {
                break;
            }
            line.extend(run_at.get(&k));
            // 标签、跳转目标正好在这一行开头不要紧。
            if breaks(k, name, call) && !(targets.contains(&k) && run_at.contains_key(&k)) {
                straight = false;
                break;
            }
        }
        line.reverse();
        // 往后：到 RETURNCODE，再到下一段字。
        let mut next = None;
        let mut ended = false;
        for (k, (name, call)) in rows.iter().enumerate().skip(n + 1) {
            if let (true, Some(r)) = (ended, run_at.get(&k)) {
                next = (!targets.contains(&k)).then_some(*r);
                break;
            }
            // 后来又改回去的；结束前还有字的。
            let again = call.as_ref().is_some_and(|c| c.label.eq_ignore_ascii_case("es.TX.APN.SET"));
            if breaks(k, name, call) || again || run_at.contains_key(&k) {
                break;
            }
            ended |= *name == "RETURNCODE";
        }
        let ([from, mark], Some(to), true) = (line.as_slice(), next, straight) else { continue };
        let at = runs.get(*from).filter(|r| !r.body().is_empty()).and_then(|_| run_msg.get(*from).copied().flatten());
        let (Some(from), Some(mark), Some(to)) = (at, entry(*mark), entry(to)) else { continue };
        let words = |n: usize| found.get(n).is_some_and(|e| has_words(&e.text));
        let code = found.get(mark).is_some_and(|e| matches!(CODES.split(&e.text).as_slice(), [Piece::Code(_)]));
        if !words(from) || !words(to) || !code {
            continue;
        }
        match out.last_mut().filter(|c| c.last() == Some(&from)) {
            Some(c) => c.extend([mark, to]),
            None => out.push(vec![from, mark, to]),
        }
    }
    Ok(out)
}

/// 合起来的译文照控制符分回各段：和 `parts` 一一对应。
fn apart(value: &str, parts: &[&Entry]) -> Option<Vec<String>> {
    let mut rest = CODES.split(value);
    let mut out = Vec::new();
    for pair in parts.chunks(2) {
        let [text, mark] = pair else {
            out.push(join(&rest));
            break;
        };
        let mark = CODES.split(&mark.text).into_iter().next()?;
        // 这一段自己有几个同样的控制符，就先跳过几个。
        let own = CODES.split(&text.text).iter().filter(|p| **p == mark).count();
        let at = rest.iter().enumerate().filter(|(_, p)| **p == mark).nth(own)?.0;
        let tail = rest.split_off(at + 1);
        rest.pop();
        out.push(join(&rest));
        out.push(join(&[mark]));
        rest = tail;
    }
    Some(out)
}

/// 列出来的条目：(编号, 原文)。接在前一段后面的、只有控制符的不列，编号照样占着。
fn listed(found: &[Entry], chains: &[Vec<usize>]) -> BTreeMap<usize, String> {
    let tails: HashSet<usize> = chains.iter().flat_map(|c| c.iter().skip(1).copied()).collect();
    let heads: HashMap<usize, &Vec<usize>> = chains.iter().filter_map(|c| Some((*c.first()?, c))).collect();
    let mut out = BTreeMap::new();
    for (n, e) in found.iter().enumerate().filter(|(n, _)| !tails.contains(n)) {
        if let Some(c) = heads.get(&n) {
            out.insert(n, c.iter().filter_map(|k| found.get(*k)).map(|e| e.text.as_str()).collect());
        } else if e.kind != Kind::Msg || has_words(&e.text) {
            out.insert(n, e.text.clone());
        }
    }
    out
}

/// 导出；没有要翻译的返回 None。`name` 写在第一行。
pub fn export(s: &Script, cx: &Cx<'_>, entry_points: &[u32], name: &str) -> Result<Option<String>> {
    let table = insertions(s, cx);
    let target_set = targets(s, cx, entry_points);
    let all = runs_with(s, cx, &table, &target_set);
    let found = entries_with(s, cx, &all)?;
    let chains = chains_with(s, cx, &all, &found, &target_set)?;
    let list = listed(&found, &chains);
    if list.is_empty() {
        return Ok(None);
    }
    let mut o = format!(
        "//! {name}\n{FORMAT}{}\n//! {}\n{}\n",
        cx.cp.name(),
        tr!("◇ 行是原文，只改 ◆ 行；//! 开头的是程序注释", "◇ lines are the original, edit the ◆ lines only; lines starting with //! are tool comments"),
        legend()
    );
    for (n, t) in table.iter().enumerate() {
        // 控制符直接写在句子里，不用说明。
        if chars::constant(t, cx.chars).is_none() {
            let _ = writeln!(o, "//! {{{}}} = {t}", n + 1);
        }
    }
    for (n, text) in &list {
        let Some(e) = found.get(*n) else { continue };
        o.push('\n');
        if !e.context.is_empty() {
            let _ = writeln!(o, "//! {}", e.context);
        }
        let _ = writeln!(o, "◇{n:08}◇{}◇{text}", e.kind.tag());
        let _ = writeln!(o, "◆{n:08}◆{}◆{text}", e.kind.tag());
    }
    Ok(Some(o))
}

/// 文本里的译文：编号 → 译文。行、编号、种类、原文有一处不匹配就报错。
fn given(text: &str, found: &[Entry], list: &BTreeMap<usize, String>) -> Result<BTreeMap<usize, String>> {
    for (n, l) in text.lines().enumerate() {
        let l = l.trim_start_matches('\u{FEFF}');
        let known = l.trim().is_empty() || l.starts_with("//") || l.starts_with(['◇', '◆']);
        ensure!(
            known,
            "{}",
            trf!(
                "第 {} 行无法解析（不是 ◇、◆、// 开头的，译文要写在一行里）：{l}",
                "line {} is not a ◇, ◆ or // line (a translation must stay on one line): {l}",
                n + 1
            )
        );
    }
    let sources = vnab_kit::pairs::sources(text)?;
    let marked = text.lines().filter(|l| l.trim_start_matches('\u{FEFF}').starts_with('◇')).count();
    ensure!(sources.len() == marked, "{}", tr!("有 ◇ 行的写法不对", "a ◇ line is malformed"));
    let mut originals: HashMap<usize, (String, String)> = HashMap::new();
    for (id, kind, value) in sources {
        ensure!(originals.insert(id, (kind, value)).is_none(), "{}", trf!("编号 {id:08} 的 ◇ 行重复", "duplicate ◇ line {id:08}"));
    }
    let mut out = BTreeMap::new();
    for (id, kind, value) in vnab_kit::pairs::parse(text)? {
        let (Some(e), Some(original)) = (found.get(id), list.get(&id)) else {
            bail!("{}", trf!("编号 {id:08}：脚本里没有这一条", "id {id:08}: the script has no such entry"));
        };
        let tag = e.kind.tag();
        ensure!(
            kind == tag,
            "{}",
            trf!(
                "编号 {id:08}：文本里写的是 {kind}，脚本里这一条是 {tag}（文本和脚本不匹配）",
                "id {id:08}: the text says {kind} but the script has {tag} here (text and script do not match)"
            )
        );
        let same = originals.get(&id).is_some_and(|(k, v)| *k == kind && v == original);
        ensure!(
            same,
            "{}",
            trf!(
                "编号 {id:08}：◇ 行缺了，或者和脚本里的原文不同（脚本里是“{original}”）；请用这个版本重新导出",
                "id {id:08}: the ◇ line is missing or differs from the script (\"{original}\"); export the text again with this version"
            )
        );
        ensure!(out.insert(id, value).is_none(), "{}", trf!("编号 {id:08} 的 ◆ 行重复", "duplicate ◆ line {id:08}"));
    }
    Ok(out)
}

/// 回注的结果。
#[derive(Debug, Clone)]
pub struct Imported {
    pub assembled: Assembled,
    /// 列出来的一共多少条。
    pub total: usize,
    /// 和原文不同的条数。
    pub changed: usize,
}

/// 句子的文字 → WORD / `_` 的行。
fn lines_of(text: &str, table: &[(String, u16)], line: &str, word: &str, insert: &str, var: u16) -> Result<Vec<String>> {
    let mut out = Vec::new();
    let mut piece = String::new();
    let flush = |piece: &mut String, out: &mut Vec<String>| {
        if !piece.is_empty() {
            out.push(format!("{line}  {word}| {}", std::mem::take(piece)));
        }
    };
    // 连着的 `\xHH` 是一个式子。
    let mut raw: Vec<u8> = Vec::new();
    let mut pieces = CODES.split(text).into_iter().peekable();
    while let Some(p) = pieces.next() {
        let t = match p {
            Piece::Code(b) => {
                flush(&mut piece, &mut out);
                let single = b.len() == 1;
                raw.extend(b);
                if !(single && matches!(pieces.peek(), Some(Piece::Code(n)) if n.len() == 1)) {
                    out.push(format!("{line}  {insert} #0:s={}", chars::expression(&std::mem::take(&mut raw), var)));
                }
                continue;
            }
            Piece::Text(t) => t,
        };
        let mut rest = t.as_str();
        while let Some(c) = rest.chars().next() {
            if c == '{'
                && let Some((n, after)) = rest.get(1..).and_then(|r| r.split_once('}'))
                && !n.is_empty()
                && n.bytes().all(|b| b.is_ascii_digit())
            {
                let k: usize = n.parse()?;
                let (e, flags) =
                    k.checked_sub(1).and_then(|k| table.get(k)).with_context(|| trf!("没有 {{{n}}} 这个插入项", "there is no insertion {{{n}}}"))?;
                flush(&mut piece, &mut out);
                let cmd = if *flags != 0 { format!("_.{flags}") } else { insert.to_owned() };
                out.push(format!("{line}  {cmd} #0:s={e}"));
                rest = after;
            } else {
                piece.push(c);
                rest = rest.get(c.len_utf8()..).unwrap_or_default();
            }
        }
    }
    flush(&mut piece, &mut out);
    Ok(out)
}

/// 把翻译文本回注进脚本；`write` 是写回编码（None = 读取编码）。
pub fn import(s: &Script, cx: &Cx<'_>, labels: &[(u32, String)], text: &str, write: Option<Codepage>) -> Result<Imported> {
    let to = write.unwrap_or(cx.cp);
    let text_cp = encoding_of(text)?;
    ensure!(
        text_cp == cx.cp,
        "{}",
        trf!("文本是按 {} 导出的，读取编码是 {}", "the text was exported as {} but the read encoding is {}", text_cp.name(), cx.cp.name())
    );
    let points: Vec<u32> = labels.iter().map(|l| l.0).collect();
    // 在 recode/rewrite 之前按原脚本一次性计算插入表、跳转目标、句子、条目与合并链，避免重复扫描。
    let orig_table = insertions_with_sites(s, cx);
    let orig_exprs: Vec<String> = orig_table.iter().map(|(t, ..)| t.clone()).collect();
    let target_set = targets(s, cx, &points);
    let all = runs_with(s, cx, &orig_exprs, &target_set);
    let found = entries_with(s, cx, &all)?;
    let chains = chains_with(s, cx, &all, &found, &target_set)?;
    let list = listed(&found, &chains);
    let mut given = given(text, &found, &list)?;
    // 分几段显示的：合成一条的分回各段。
    for c in &chains {
        let Some(value) = c.first().and_then(|head| given.remove(head)) else { continue };
        let parts: Vec<&Entry> = c.iter().filter_map(|k| found.get(*k)).collect();
        let Some(values) = apart(&value, &parts) else {
            bail!(
                "{}",
                trf!(
                    "编号 {:08}：这句话分几段显示，译文里要留着段之间的控制符（{}）",
                    "id {:08}: this line is shown in parts, keep the control code between them ({})",
                    c.first().copied().unwrap_or_default(),
                    parts.get(1).map(|e| e.text.as_str()).unwrap_or_default()
                )
            );
        };
        given.extend(c.iter().copied().zip(values));
    }
    let mut new_runs: BTreeMap<usize, (Option<String>, Option<String>)> = BTreeMap::new();
    let mut new_args: BTreeMap<usize, BTreeMap<usize, (usize, String)>> = BTreeMap::new();
    let mut changed = 0;
    for (id, value) in given {
        let e = found.get(id).context(tr!("编号超出范围", "id out of range"))?;
        if value == e.text {
            continue;
        }
        changed += 1;
        match e.place {
            Place::Run(k) => {
                let slot = new_runs.entry(k).or_default();
                if e.kind == Kind::Name {
                    ensure!(!value.is_empty(), "{}", trf!("编号 {id:08}：名字不能为空", "id {id:08}: a name must not be empty"));
                    slot.0 = Some(value);
                } else {
                    slot.1 = Some(value);
                }
            }
            Place::Arg(a, m) => {
                new_args.entry(a).or_default().insert(m, (id, value));
            }
        }
    }
    // 先整个换编码（只换给人看的），再换参数里的字符串。
    let base = asm::recode(s, cx.commands, cx.cp, to, &|a, m| cx.flow.class(cx.id, a, m) == Class::Text)?;
    let edited = asm::rewrite(&base, cx.commands, |a, _, old| {
        let Some(list) = new_args.get(&a) else { return Ok(old.to_vec()) };
        expr::map_strings(old, |m, inner| match list.get(&m) {
            Some((id, v)) => encoding::encode(v, to).with_context(|| trf!("编号 {id:08}", "id {id:08}")),
            None => Ok(inner.to_vec()),
        })
    })?;
    // 句子：换掉那几行。先核对没改的能编回原样（编不回的布局会丢数据），并复用本次反汇编行。
    let env = Env { labels: labels.to_vec(), ..Env::new(cx.commands) };
    let rows = asm::disassemble_rows(&edited, to, &env)?;
    let wanted_sites: HashSet<usize> = orig_table.iter().map(|(_, idx, _)| *idx).collect();
    let mut edited_exprs: HashMap<usize, String> = HashMap::with_capacity(wanted_sites.len());
    for (idx, _, _, args) in edited.each() {
        if wanted_sites.contains(&idx)
            && let Some(v) = args.first().and_then(|a| edited.value(a))
        {
            edited_exprs.insert(idx, expr::to_text(v, to));
        }
    }
    let table: Vec<(String, u16)> = orig_table.into_iter().map(|(orig_t, idx, flags)| (edited_exprs.remove(&idx).unwrap_or(orig_t), flags)).collect();
    let mut replaced: HashMap<usize, (usize, Vec<String>)> = HashMap::new();
    // `new_runs` 按句子编号升序，`r.first` 单调递增且互不重叠，单次 O(I) 扫描即可取完所有原 flags。
    let mut inst_iter = s.each().peekable();
    for (k, (name, body)) in new_runs {
        let r = all.get(k).context(tr!("句子序号越界", "line index out of range"))?;
        // 没改的那部分是原文：换成写回的编码。
        let kept = |t: &str| -> Result<String> {
            let t = if to == cx.cp { t.to_owned() } else { encoding::recode(t, cx.cp, to)? };
            ensure!(to == cx.cp || !chars::undecodable(&t), "{}", trf!("“{t}” 里有不是 {} 的字节", "\"{t}\" has bytes that are not {}", cx.cp.name()));
            Ok(t)
        };
        let mut t = String::new();
        if let Some((range, rest)) = &r.speaker {
            t.push_str(&kept(r.text.get(..range.start).unwrap_or_default())?);
            t.push_str(&name.map_or_else(|| kept(r.name()), Ok)?);
            t.push_str(&kept(r.text.get(range.end..*rest).unwrap_or_default())?);
        }
        t.push_str(&body.map_or_else(|| kept(r.body()), Ok)?);
        let line = format!("{:>5}", s.lines.get(r.first).copied().context(tr!("没有行号", "no line number"))?);
        // 保留原句里 WORD / `_` 的非零 inst.flags。
        let mut word_flags = 0u16;
        let mut ctrl_flags = None;
        let mut any_insert_flags = 0u16;
        while let Some(&(idx, _, _, _)) = inst_iter.peek() {
            if idx < r.first {
                inst_iter.next();
                continue;
            }
            if idx >= r.end {
                break;
            }
            let Some((_, inst, _, args)) = inst_iter.next() else { break };
            match cx.commands.name(inst.op) {
                Some("WORD") if word_flags == 0 && inst.flags != 0 => word_flags = inst.flags,
                Some("_") => {
                    let is_ctrl = args.first().and_then(|a| s.value(a)).is_some_and(|v| chars::constant(&expr::to_text(v, cx.cp), cx.chars).is_some());
                    if is_ctrl {
                        if ctrl_flags.is_none() || ctrl_flags == Some(0) {
                            ctrl_flags = Some(inst.flags);
                        }
                    } else if any_insert_flags == 0 && inst.flags != 0 {
                        any_insert_flags = inst.flags;
                    }
                }
                _ => {}
            }
        }
        let word_cmd = if word_flags == 0 { "WORD".to_owned() } else { format!("WORD.{word_flags}") };
        let insert_flags = ctrl_flags.unwrap_or(any_insert_flags);
        let insert_cmd = if insert_flags == 0 { "_".to_owned() } else { format!("_.{insert_flags}") };
        replaced.insert(r.first, (r.end, lines_of(&t, &table, &line, &word_cmd, &insert_cmd, cx.chars)?));
    }
    let mut o = String::new();
    let mut skip_to = 0;
    for row in &rows {
        match row.inst {
            Some(i) if i < skip_to => continue,
            Some(i) => {
                if let Some((end, list)) = replaced.remove(&i) {
                    skip_to = end;
                    for l in list {
                        o.push_str(&l);
                        o.push('\n');
                    }
                    continue;
                }
            }
            None => {}
        }
        o.push_str(&row.text);
        o.push('\n');
    }
    let assembled = asm::assemble(&o, cx.commands)?;
    if changed == 0 && to == cx.cp {
        ensure!(assembled.script == *s, "{}", tr!("脚本的文本形式读不回原样", "the text form of this script does not read back identically"));
    }
    Ok(Imported { assembled, total: list.len(), changed })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::asm::tests::commands;
    use crate::tables::Label;
    use crate::version::Version;

    /// 选项、出错信息（给人看的）、放声音（文件名）、看不懂的命令；跳转用的标签。
    const FRAME: &str = concat!(
        "LABEL ES.SEL\n",
        "  900  LET s:$2000(1) = s:$55(1)\n",
        "  900  CGACT ID:s=\"SEL\", SETSTR:s=$2000(@48), TEXT:i=1\n",
        "  900  GO #0:s=$55(2)\n",
        "LABEL ES.SND\n",
        "  901  SOUND ID:s=\"S\", FILE:s=\"bgm/\" + $55(1)\n",
        "  901  DIALOG STR:s=\"[\" + $55(1) + \"]がありません\"\n",
        "  901  RETURN\n",
        "LABEL ES.PLUG\n",
        "  902  PLUG NAME:s=$55(1)\n",
        "  902  RETURN\n",
        "LABEL es.TX.APN.SET\n",
        "  903  LET i:@1500 = i:@53(1)\n",
        "  903  RETURN\n",
        "LABEL ES.TALK\n",
        "  904  WORD| 割り込み\n",
        "  904  RETURN\n",
    );

    const SRC: &str = concat!(
        ".version 555\n.encoding cp932\n",
        "    1  GOSUB #0:s=\"ES.PLUG\", PSTR:s=\"立ち絵\", PINT:i=3\n",
        "    1  GOSUB #0:s=\"ES.SND\", PSTR:s=\"朝の曲\"\n",
        "    2  WORD| ユリナ「おはよう\n",
        "    2  _ #0:s=$127(239) + $127(240)\n",
        "    2  WORD| ございます」\n",
        "    2  RETURNCODE codes=[1]\n",
        "    3  IF cond:i=@1000 == 1, else=none, end=L8\n",
        "    4  WORD| 【聖一】「{5}」\n",
        "L8:\n",
        "    5  IFEND\n",
        "LABEL 選択\n",
        "    6  WORD| 　地の文\n",
        "    7  GOSUB #0:s=\"ES.SEL\", PSTR:s=\"助ける\" + \"OK\", PSTR2:s=\"選択\"\n",
        "    8  END\n",
    );

    struct Setup {
        script: Script,
        commands: Commands,
        eris: Eris,
        flow: Flow,
        labels: Vec<(u32, String)>,
    }

    impl Setup {
        fn new(src: &str) -> Self {
            let commands = commands();
            let a = asm::assemble(&format!("{src}{FRAME}"), &commands).unwrap();
            let table: Vec<Label> = a.labels.iter().map(|(n, i)| Label { name: n.clone(), instruction: *i, script: 1, if_depth: 0, loop_depth: 0 }).collect();
            let flow = Flow::build(&[(1, &a.script)], &commands, &table, Version::of(555).unwrap(), Codepage::Cp932).unwrap();
            let names = vec![("ユリナ".into(), "ユリナ".into())];
            let eris = Eris { names, marks: vec!["「".into()], ..Eris::default() };
            let labels = a.labels.iter().map(|(n, i)| (*i, n.clone())).collect();
            Self { script: a.script, commands, eris, flow, labels }
        }

        fn cx(&self) -> Cx<'_> {
            Cx { commands: &self.commands, eris: &self.eris, flow: &self.flow, id: 1, cp: Codepage::Cp932, chars: 127 }
        }

        fn points(&self) -> Vec<u32> {
            self.labels.iter().map(|l| l.0).collect()
        }

        fn export(&self) -> String {
            export(&self.script, &self.cx(), &self.points(), "t").unwrap().unwrap()
        }

        fn import(&self, text: &str, write: Option<Codepage>) -> Result<Imported> {
            import(&self.script, &self.cx(), &self.labels, text, write)
        }

        fn show(&self, s: &Script, cp: Codepage) -> String {
            asm::disassemble(s, cp, &Env::new(&self.commands)).unwrap()
        }
    }

    #[test]
    fn export_and_import() {
        let x = Setup::new(SRC);
        let list: Vec<(Kind, String)> = entries(&x.script, &x.cx(), &x.points()).unwrap().into_iter().map(|e| (e.kind, e.text)).collect();
        assert_eq!(
            list[..8],
            [
                // 看不懂的命令：列出来，改了才写。文件名不列。
                (Kind::Raw, "立ち絵".into()),
                (Kind::Name, "ユリナ".into()),
                (Kind::Msg, "「おはよう\\nございます」".into()),
                // 没有定义的名字不认。
                (Kind::Msg, "【聖一】「{\\x7B}5}」".into()),
                (Kind::Msg, "　地の文".into()),
                // 选项是给人看的，纯英文的也列；标签不列。
                (Kind::Str, "助ける".into()),
                (Kind::Str, "OK".into()),
                (Kind::Str, "[".into()),
            ]
        );
        let text = x.export();
        assert!(text.contains("//! format = 2, encoding = cp932\n") && text.contains("//! GOSUB ES.SEL") && text.contains("◇raw◇立ち絵"), "{text}");
        let same = x.import(&text, None).unwrap();
        assert_eq!((same.changed, &same.assembled.script), (0, &x.script));
        // 改：加两个换行、改名字、改字符串；写成 GBK。
        let edited = text
            .replace("◆00000001◆name◆ユリナ", "◆00000001◆name◆尤莉娜")
            .replace("◆00000002◆msg◆「おはよう\\nございます」", "◆00000002◆msg◆「早\\n上\\n好」")
            .replace("◆00000005◆str◆助ける", "◆00000005◆str◆救她");
        let got = x.import(&edited, Some(Codepage::Gbk)).unwrap();
        assert_eq!((got.changed, got.assembled.labels.len()), (3, x.labels.len()));
        // 多了两条指令：标签后移了。
        assert_eq!(got.assembled.labels[0].1, x.labels[0].0 + 2);
        let t = x.show(&got.assembled.script, Codepage::Gbk);
        assert!(t.contains("WORD| 尤莉娜「早\n") && t.contains("WORD| 好」\n") && t.contains("PSTR:s=\"救她\" + \"OK\""), "{t}");
        // 没译的正文换了编码；文件名、标签、看不懂的还是原来的字节。
        assert!(t.contains("WORD| 　地の文") && t.contains("がありません") && !t.contains("朝の曲") && !t.contains("立ち絵"), "{t}");
        let old = x.show(&got.assembled.script, Codepage::Cp932);
        assert!(old.contains("\"朝の曲\"") && old.contains("PSTR2:s=\"選択\"") && old.contains("\"立ち絵\""), "{old}");
        // 看不懂的改了就写。
        let got = x.import(&text.replace("◆raw◆立ち絵", "◆raw◆立绘"), Some(Codepage::Gbk)).unwrap();
        assert!(x.show(&got.assembled.script, Codepage::Gbk).contains("PSTR:s=\"立绘\""));
    }

    /// 控制符直接写在句子里。
    #[test]
    fn control_codes_are_readable() {
        let src = SRC.replace("ございます」", "ご\\ざい{5}ます」").replace(
            "    6  WORD| 　地の文\n",
            "    6  _ #0:s=$127(239) + $127(243)\n    6  RETURNCODE codes=[1]\n    6  WORD| 　地の文\n    6  _ #0:s=$1001(3)\n    6  _ #0:s=$127(13) + $127(10)\n",
        );
        let x = Setup::new(&src);
        let text = x.export();
        assert!(text.contains("\n//! \\n ") && !text.contains("{1}") && text.contains("//! {3} = $1001(3)"), "{text}");
        assert!(
            text.contains("◇msg◇「おはよう\\nご\\ざい{\\x7B}5}ます」") && text.contains("◇msg◇　地の文{3}\\x0D\\x0A\n") && !text.contains("◇\\c\n"),
            "{text}"
        );
        let same = x.import(&text, None).unwrap();
        assert_eq!((same.changed, &same.assembled.script), (0, &x.script));
        // 改：换行换成等点击加换行。
        let new = x.import(&text.replace("◆msg◆「おはよう\\nご", "◆msg◆「おはよう\\c\\nX\\ご"), None).unwrap();
        let t = x.show(&new.assembled.script, Codepage::Cp932);
        assert!(t.contains("_ #0:s=$127(239) + $127(243)\n    2  _ #0:s=$127(239) + $127(240)\n    2  WORD| X\\ご\\ざい"), "{t}");
        let folded = chars::fold_text(&t, 127);
        assert!(folded.contains("_ #0:s=<\\c>\n") && asm::assemble(&folded, &x.commands).unwrap().script == new.assembled.script, "{folded}");
    }

    /// 分几段显示的一句话是一条；只按指令流认。
    #[test]
    fn parts_of_one_line_are_joined() {
        let src = concat!(
            ".version 555\n.encoding cp932\n",
            "    1  WORD| ユリナ「あ\n",
            "    1  LET i:@1000 = i:1\n",
            "    1  _ #0:s=$127(239) + $127(243)\n",
            "    1  GOSUB #0:s=\"es.TX.APN.SET\", PINT:i=1\n",
            "    1  RETURNCODE codes=[1]\n",
            "    2  GOSUB #0:s=\"ES.SND\", PSTR:s=\"a\"\n",
            "    3  WORD| い」\n",
            "    3  RETURNCODE codes=[0]\n",
            "    4  WORD| 「う\n",
            "    4  LET i:@1000 = i:1\n",
            "    4  _ #0:s=$127(239) + $127(243)\n",
            "    4  RETURNCODE codes=[1]\n",
            "    5  WORD| え」\n",
            "    6  END\n",
        );
        let x = Setup::new(src);
        let text = x.export();
        assert!(text.contains("◆00000001◆msg◆「あ\\cい」\n") && !text.contains("◆00000003◆") && text.contains("◆00000004◆msg◆「う\n"), "{text}");
        assert_eq!(x.import(&text, None).unwrap().changed, 0);
        let new = x.import(&text.replace("◆「あ\\cい」", "◆「啊\\n呀\\c一」"), Some(Codepage::Gbk)).unwrap();
        let t = x.show(&new.assembled.script, Codepage::Gbk);
        assert!(new.changed == 2 && t.contains("WORD| ユリナ「啊\n") && t.contains("    3  WORD| 一」\n") && t.matches("$127(243)").count() == 2, "{t}");
        assert!(x.import(&text.replace("◆「あ\\cい」", "◆「啊一」"), None).is_err());
        // 一段一条的（以前的写法）不认。
        assert!(x.import(&text.replace("◆「あ\\cい」", "◆「啊\n◇00000003◇msg◇い」\n◆00000003◆msg◆一」"), None).is_err());
        // 中间有标签、跳转、会显示正文的调用、不知道是谁的调用、不是常量的开关、又关掉的、没有换行的：不合并。
        let sound = "    2  GOSUB #0:s=\"ES.SND\", PSTR:s=\"a\"\n";
        for (a, b) in [
            (sound, "LABEL MID\n    2  END\n"),
            (sound, "    2  IF cond:i=@1 == 1, else=none, end=L90\nL90:\n    2  IFEND\n"),
            (sound, "    2  GOSUB #0:s=\"ES.TALK\"\n"),
            (sound, "    2  GOSUB #0:s=\"NOPE\"\n"),
            (sound, "    2  GOSUB #0:s=$1001\n"),
            (sound, "    2  GO #0:s=\"ES.TALK\"\n"),
            (sound, "    2  GOSUB #0:s=\"es.TX.APN.SET\", PINT:i=0\n"),
            ("PINT:i=1", "PINT:i=@1000"),
            ("PINT:i=1", "PINT:i=0"),
            ("    1  RETURNCODE codes=[1]\n", ""),
            ("WORD| い」", "WORD| ユリナ「い」"),
            ("    1  LET i:@1000 = i:1\n", "    1  IF cond:i=@1 == 1, else=none, end=L91\nL91:\n    1  IFEND\n"),
        ] {
            let y = Setup::new(&src.replacen(a, b, 1));
            assert!(y.export().contains("msg◆「あ\n"), "{b}");
        }
    }

    #[test]
    fn bad_translations_are_refused() {
        let x = Setup::new(SRC);
        let text = x.export();
        for (a, b) in [
            ("◆00000002◆msg◆", "◆00000099◆msg◆"),
            ("◆00000001◆name◆ユリナ", "◆00000001◆msg◆x"),
            ("◆00000002◆msg◆「", "◆00000002◆msg◆{9}「"),
            ("◆00000005◆str◆助ける", "◆00000005◆str◆a\"b"),
            ("◆00000001◆name◆ユリナ", "◆00000001◆name◆"),
            ("◆00000001◆name◆", "◆x◆name◆"),
            // 写成两行的、◇ 行改了 / 删了 / 写坏了、◆ 行重复的。
            ("◆msg◆　地の文", "◆msg◆　地\nの文"),
            ("◇msg◇　地の文", "◇msg◇地の文"),
            ("◇00000004◇msg◇　地の文\n", ""),
            ("◇00000004◇msg◇", "◇00000004◇"),
            ("◆00000004◆msg◆　地の文", "◆00000004◆msg◆　地の文\n◆00000004◆msg◆　地の文"),
            // 没有格式行、格式不对、编码不对。
            ("//! format = 2, encoding = cp932\n", ""),
            ("//! format = 2", "//! format = 1"),
            ("encoding = cp932", "encoding = gbk"),
            // cp932 写不出来的字。
            ("◆msg◆　地の文", "◆msg◆你们"),
        ] {
            assert!(text.contains(a), "{a}");
            assert!(x.import(&text.replacen(a, b, 1), None).is_err(), "{b}");
        }
        // 没写 ◆ 行的条目保持原文。
        let cut: String = text.lines().filter(|l| !l.starts_with("◆00000004")).map(|l| format!("{l}\n")).collect();
        assert_eq!(x.import(&cut, None).unwrap().changed, 0);
        // 布局编不回原样的：改一句也不行（会丢数据）。
        let mut odd = Setup::new(SRC);
        odd.script.data.extend(b"tail");
        assert!(odd.import(&text.replacen("◆msg◆　地の文", "◆msg◆　字", 1), None).is_err());
        // 换编码时有解不出的字节：报错。
        let mut bad = Setup::new(SRC);
        let at = bad.script.data.windows(2).position(|w| w == b"\x92\x6e").unwrap();
        bad.script.data[at] = 0xFD;
        let text = bad.export();
        assert!(chars::undecodable(&text) && bad.import(&text, None).is_ok() && bad.import(&text, Some(Codepage::Gbk)).is_err());
    }

    /// 改写正文时保留原 WORD / `_` 的非零 inst.flags，并在换编码前固定 `{n}` 插入映射表避免索引漂移。
    #[test]
    fn import_preserves_flags_and_locks_insertion_table() {
        let src = concat!(
            ".version 555\n.encoding cp932\n",
            "    1  WORD.42| こんにちは\n",
            "    1  _.7 #0:s=$127(239) + $127(240)\n",
            "    1  _.9 #0:s=$5000\n",
            "    1  WORD.42| さようなら\n",
            "    1  RETURNCODE codes=[1]\n",
            "    2  END\n",
        );
        let x = Setup::new(src);
        let text = x.export();
        assert!(text.contains("こんにちは\\n{2}さようなら"), "{text}");
        let new = x.import(&text.replace("◆msg◆こんにちは\\n{2}さようなら", "◆msg◆你好\\n{2}再见"), Some(Codepage::Gbk)).unwrap();
        let t = x.show(&new.assembled.script, Codepage::Gbk);
        assert!(t.contains("WORD.42| 你好"), "{t}");
        assert!(t.contains("_.7 #0:s=$127(239) + $127(240)"), "{t}");
        assert!(t.contains("_.9 #0:s=$5000"), "{t}");
        assert!(t.contains("WORD.42| 再见"), "{t}");

        // 两个原本在 cp932 下不同字节（0x8754 / 0xFA4A 都是 Ⅰ）、换到 GBK 后变成同串的 `_` 插入项，
        // 后面还有第三个插入项 $5000（{3}）：固定映射表后 {3} 仍准确对应 $5000，不偏移。
        let mut s_two = Setup::new(concat!(
            ".version 555\n.encoding cp932\n",
            "    1  WORD| 前\n",
            "    1  _ #0:s=\"AA\"\n",
            "    1  _ #0:s=\"BB\"\n",
            "    1  _ #0:s=$5000\n",
            "    1  WORD| 后\n",
            "    2  END\n",
        ));
        let patch_lit = |data: &mut Vec<u8>, needle: &[u8], repl: &[u8]| {
            let pos = data.windows(needle.len()).position(|w| w == needle).unwrap();
            data.splice(pos..pos + needle.len(), repl.iter().copied());
        };
        let mut s_raw = s_two.script.clone();
        patch_lit(&mut s_raw.data, b"\"AA\"", &[b'"', 0x87, 0x54, b'"']);
        patch_lit(&mut s_raw.data, b"\"BB\"", &[b'"', 0xFA, 0x4A, b'"']);
        s_two.script = s_raw;
        s_two.flow = Flow::build(&[(1, &s_two.script)], &s_two.commands, &[], Version::of(555).unwrap(), Codepage::Cp932).unwrap();
        let text = s_two.export();
        assert!(text.contains("前{1}{2}{3}后"), "{text}");
        let imp = s_two.import(&text.replace("◆msg◆前{1}{2}{3}后", "◆msg◆改{1}{2}{3}完"), Some(Codepage::Gbk)).unwrap();
        let listed = s_two.show(&imp.assembled.script, Codepage::Gbk);
        assert!(listed.contains("_ #0:s=$5000"), "{listed}");
    }
}
