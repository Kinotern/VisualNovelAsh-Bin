//! ◇◆ 文本格式（与常见汉化工具的 ◇◆ 双行格式相同，现有汉化文本可直接导入）。
//!
//! ```text
//! ◇A0000000F◇原文          ◆A0000000F◆译文          说话人名（A + 十六进制下标）
//! ◇B00000003◇choice◇原文   ◆B00000003◆choice◆译文   选项
//! ◇C00000010◇name◇说话人   ◆C00000010◆name◆说话人   正文的说话人（只读，改名请改 A 段）
//! ◇C00000010◇msg◇原文      ◆C00000010◆msg◆译文      正文；分支正文写成 msg◆branch01◆译文
//! ```
//!
//! ◇ 行是原文，导入时忽略；只读 ◆ 行。正文里的换行写成 `\n`（[`vnab_core::control`]；正文自己的反斜杠后面正好是 n 的写成两个），
//! 玩家起的名字等控制码写成 `message_config.ini` 里定义的占位符，其他字节写成 `{\xHH}`。

use std::collections::{BTreeMap, HashMap};
use std::fmt::Write;

use anyhow::{Context, Result, bail};
use vnab_core::control::{Codes, Piece};

use super::MessageFile;
use crate::text::{self, Codepage, Placeholders};

/// 解码后的可编辑文本。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Texts {
    pub names: Vec<String>,
    pub choices: Vec<String>,
    pub bodies: Vec<String>,
}

impl Texts {
    pub fn decode(msg: &MessageFile, cp: Codepage, ph: &Placeholders) -> Self {
        let d = |b: &Vec<u8>| text::decode_with(b, cp, ph);
        Self { names: msg.names.iter().map(d).collect(), choices: msg.choices.iter().map(d).collect(), bodies: msg.bodies.iter().map(|b| d(&b.text)).collect() }
    }

    /// 每一条都编得回原来的字节（占位符、转义没有歧义）。有一条不行就报错并列出来。
    pub fn verify(&self, msg: &MessageFile, cp: Codepage, ph: &Placeholders) -> Result<()> {
        let mut bad = Vec::new();
        let mut check = |prefix: char, i: usize, s: &str, raw: &[u8]| {
            if text::encode_with(s, cp, ph).ok().as_deref() != Some(raw) {
                bad.push(format!("{prefix}{i:08X}"));
            }
        };
        self.names.iter().zip(&msg.names).enumerate().for_each(|(i, (s, r))| check('A', i, s, r));
        self.choices.iter().zip(&msg.choices).enumerate().for_each(|(i, (s, r))| check('B', i, s, r));
        self.bodies.iter().zip(&msg.bodies).enumerate().for_each(|(i, (s, r))| check('C', i, s, &r.text));
        if !bad.is_empty() {
            let shown: Vec<&str> = bad.iter().take(20).map(String::as_str).collect();
            bail!(
                "{}",
                tr!(
                    format!("{} 条文本按 {} 解出来编不回原字节：{}", bad.len(), cp.name(), shown.join("、")),
                    format!(
                        "{} {} decoded as {} {} not encode back to the original bytes: {}",
                        bad.len(),
                        vnab_core::log::noun(bad.len(), "texts"),
                        cp.name(),
                        vnab_core::log::verb(bad.len(), "does", "do"),
                        shown.join(", ")
                    )
                )
            );
        }
        Ok(())
    }

    /// 编码回 `msg`（覆盖名字、选项、正文）。无法编码的条目会全部列出来。
    pub fn encode_into(&self, msg: &mut MessageFile, cp: Codepage, ph: &Placeholders) -> Result<()> {
        let mut errors = Vec::new();
        let mut enc = |id: String, s: &str| -> Vec<u8> {
            text::encode_with(s, cp, ph).unwrap_or_else(|e| {
                errors.push(trf!("{id}：{e}", "{id}: {e}"));
                Vec::new()
            })
        };
        msg.names = self.names.iter().enumerate().map(|(i, s)| enc(format!("A{i:08X}"), s)).collect();
        msg.choices = self.choices.iter().enumerate().map(|(i, s)| enc(format!("B{i:08X}"), s)).collect();
        for (i, (body, s)) in msg.bodies.iter_mut().zip(&self.bodies).enumerate() {
            body.text = enc(format!("C{i:08X}"), s);
        }
        if !errors.is_empty() {
            let shown: Vec<&str> = errors.iter().take(20).map(String::as_str).collect();
            bail!(
                "{}",
                tr!(
                    format!("{} 条文本无法用 {} 编码：\n  {}", errors.len(), cp.name(), shown.join("\n  ")),
                    format!("{} {} cannot be encoded in {}:\n  {}", errors.len(), vnab_core::log::noun(errors.len(), "texts"), cp.name(), shown.join("\n  "))
                )
            );
        }
        Ok(())
    }
}

/// 正文里的控制符：只有换行。
const CODES: Codes = Codes { named: &[(b"\n", 'n')], hex: false };

fn escape(s: &str) -> String {
    s.split('\n').map(|part| CODES.escape(part)).collect::<Vec<_>>().join("\\n")
}

fn unescape(s: &str) -> String {
    CODES.split(s).into_iter().map(|p| if let Piece::Text(t) = p { t } else { "\n".to_owned() }).collect()
}

/// 正文 → 分支标记（`branch01` …，仅 Commands 里有多个正文时）。
fn branches(msg: &MessageFile) -> HashMap<usize, String> {
    let mut out = HashMap::new();
    // 旧版没有 ver4 那种“默认名 / 自定义名”分支，块里的多条正文不标分支。
    if msg.legacy.is_some() {
        return out;
    }
    for c in msg.commands.iter().filter(|c| c.bodies.len() > 1) {
        for (i, &b) in c.bodies.iter().enumerate() {
            if let Ok(b) = usize::try_from(b)
                && b < msg.bodies.len()
            {
                out.insert(b, format!("branch{:02}", i + 1));
            }
        }
    }
    out
}

/// 正文 → 说话人：引用它的各个 Command 的名字（Command 才是说话人的归属，几个不同的都列出来，按 Command 顺序）。
pub fn speakers(msg: &MessageFile) -> HashMap<usize, Vec<usize>> {
    let mut out: HashMap<usize, Vec<usize>> = HashMap::new();
    for c in &msg.commands {
        let Some(name) = usize::try_from(c.name).ok().filter(|&n| n < msg.names.len()) else { continue };
        for b in c.bodies.iter().filter_map(|&b| usize::try_from(b).ok()) {
            let list = out.entry(b).or_default();
            if !list.contains(&name) {
                list.push(name);
            }
        }
    }
    out
}

fn section(out: &mut String, title: &str) {
    let _ = writeln!(out, "//!==================================================\n;! {title}\n//!==================================================");
}

/// 写正文块的辅助：说话人行 + 正文行。
pub struct BlockWriter<'a> {
    texts: &'a Texts,
    speakers: HashMap<usize, Vec<usize>>,
    branches: HashMap<usize, String>,
}

impl<'a> BlockWriter<'a> {
    pub fn new(msg: &MessageFile, texts: &'a Texts) -> Self {
        Self { texts, speakers: speakers(msg), branches: branches(msg) }
    }

    pub fn name(&self, out: &mut String, i: usize) {
        let t = escape(&self.texts.names[i]);
        let _ = writeln!(out, "◇A{i:08X}◇{t}\n◆A{i:08X}◆{t}\n");
    }

    pub fn choice(&self, out: &mut String, i: usize) {
        let t = escape(&self.texts.choices[i]);
        let _ = writeln!(out, "◇B{i:08X}◇choice◇{t}\n◆B{i:08X}◆choice◆{t}\n");
    }

    pub fn body(&self, out: &mut String, i: usize) {
        if let Some(list) = self.speakers.get(&i) {
            let s = list.iter().map(|&n| escape(&self.texts.names[n])).collect::<Vec<_>>().join("／");
            let _ = writeln!(out, "◇C{i:08X}◇name◇{s}\n◆C{i:08X}◆name◆{s}\n");
        }
        let t = escape(&self.texts.bodies[i]);
        match self.branches.get(&i) {
            Some(b) => {
                let _ = writeln!(out, "◇C{i:08X}◇msg◇{b}◇{t}\n◆C{i:08X}◆msg◆{b}◆{t}\n");
            }
            None => {
                let _ = writeln!(out, "◇C{i:08X}◇msg◇{t}\n◆C{i:08X}◆msg◆{t}\n");
            }
        }
    }
}

/// 整个 message.dat → 文本。
pub fn export(msg: &MessageFile, texts: &Texts) -> String {
    let w = BlockWriter::new(msg, texts);
    let mut out = String::with_capacity(texts.bodies.iter().map(|b| b.len() * 2 + 40).sum());
    section(&mut out, tr!("第 1 节：人名", "Section 1: Names"));
    (0..texts.names.len()).for_each(|i| w.name(&mut out, i));
    section(&mut out, tr!("第 2 节：选项", "Section 2: Choices"));
    (0..texts.choices.len()).for_each(|i| w.choice(&mut out, i));
    section(&mut out, tr!("第 3 节：对话正文", "Section 3: Dialogue Flow"));
    (0..texts.bodies.len()).for_each(|i| w.body(&mut out, i));
    section(&mut out, tr!("第 4 节：指令（仅供分析）", "Section 4: Commands (For analysis only)"));
    out.push_str(&commands(msg));
    out
}

/// 整个 message.dat → 文本，并按脚本标注（和按脚本拆分的文件一样的信息）：选项、对白按“哪个脚本用到”分段，
/// 段首写 `; ── 脚本名  起止编号 (条数)`，被多个脚本共用的条目前写 `; used by: …`。注释行导入时忽略。
pub fn export_annotated(msg: &MessageFile, texts: &Texts, uses: &[ScriptUse]) -> String {
    let mut body_owner: Vec<Vec<usize>> = vec![Vec::new(); texts.bodies.len()];
    let mut choice_owner: Vec<Vec<usize>> = vec![Vec::new(); texts.choices.len()];
    let own = |list: &mut Vec<Vec<usize>>, i: usize, s: usize| {
        if let Some(o) = list.get_mut(i)
            && !o.contains(&s)
        {
            o.push(s);
        }
    };
    for (s, u) in uses.iter().enumerate() {
        for item in &u.items {
            match item {
                Ok(b) => own(&mut body_owner, *b, s),
                Err(group) => group.iter().for_each(|&c| own(&mut choice_owner, c, s)),
            }
        }
    }
    let w = BlockWriter::new(msg, texts);
    let mut out = String::with_capacity(texts.bodies.iter().map(|b| b.len() * 2 + 40).sum());
    section(&mut out, tr!("第 1 节：人名", "Section 1: Names"));
    (0..texts.names.len()).for_each(|i| w.name(&mut out, i));
    section(&mut out, tr!("第 2 节：选项", "Section 2: Choices"));
    annotate(&mut out, &choice_owner, 'B', uses, |out, i| w.choice(out, i));
    section(&mut out, tr!("第 3 节：对话正文", "Section 3: Dialogue Flow"));
    annotate(&mut out, &body_owner, 'C', uses, |out, i| w.body(out, i));
    section(&mut out, tr!("第 4 节：指令（仅供分析）", "Section 4: Commands (For analysis only)"));
    out.push_str(&commands(msg));
    out
}

/// 按第一个用到它的脚本把连续的条目分段写出，段首注明脚本和范围。
fn annotate(out: &mut String, owners: &[Vec<usize>], prefix: char, uses: &[ScriptUse], mut write: impl FnMut(&mut String, usize)) {
    let mut i = 0;
    while i < owners.len() {
        let key = owners[i].first().copied();
        let end = (i + 1..owners.len()).find(|&j| owners[j].first().copied() != key).unwrap_or(owners.len());
        let label = key.map_or(tr!("（未被任何脚本引用）", "(not referenced by any script)"), |s| uses[s].file.as_str());
        let _ = writeln!(out, ";! ── {label}  {prefix}{i:08X}–{prefix}{:08X} ({})\n", end - 1, crate::cmd::qty(end - i, "条", "entries"));
        for (k, o) in owners.iter().enumerate().take(end).skip(i) {
            if o.len() > 1 {
                let names: Vec<&str> = o.iter().map(|&s| uses[s].file.as_str()).collect();
                let _ = writeln!(out, "{}", trf!(";! 共用于：{}", ";! used by: {}", names.join(", ")));
            }
            write(out, k);
        }
        i = end;
    }
}

pub fn commands(msg: &MessageFile) -> String {
    let mut out = String::new();
    for (i, c) in msg.commands.iter().enumerate() {
        let params: Vec<String> = c.bodies.iter().map(i32::to_string).collect();
        let _ = writeln!(out, "//! Command[{i:04}]: Id={}, Params=[{}]", c.name, params.join(", "));
    }
    out
}

/// 一条译文行。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Line {
    pub kind: char,
    pub index: usize,
    /// C 段是 `name` / `msg`，B 段是 `choice`，A 段为空。
    pub tag: &'static str,
    /// 标签之后的原样文字（C 段的 msg 可能带着 `branchNN◆`，换行还写成 `\n`）。
    pub text: String,
}

/// 解析一行 `◆A########◆文本`、`◆B########◆choice◆文本`、`◆C########◆name|msg◆文本`。
/// 不是 ◆ 开头的行为 None；◆ 开头而不合写法的报错（免得写坏一个标点译文就悄悄不回注）。
pub fn parse_line(line: &str) -> Result<Option<Line>> {
    let Some(rest) = line.strip_prefix('◆') else { return Ok(None) };
    let parsed = (|| {
        let mut chars = rest.chars();
        let kind = chars.next()?;
        let tags: &[&'static str] = match kind {
            'A' => &[""],
            'B' => &["choice"],
            'C' => &["name", "msg"],
            _ => return None,
        };
        let hex = rest.get(1..9).filter(|h| h.bytes().all(|b| b.is_ascii_hexdigit()))?;
        let index = usize::from_str_radix(hex, 16).ok()?;
        let body = rest.get(9..)?.strip_prefix('◆')?;
        let (tag, text) = tags.iter().find_map(|t| if t.is_empty() { Some((*t, body)) } else { Some((*t, body.strip_prefix(t)?.strip_prefix('◆')?)) })?;
        Some(Line { kind, index, tag, text: text.to_owned() })
    })();
    parsed.map(Some).with_context(|| {
        tr!(
            "◆ 行应写成 ◆A编号◆译文、◆B编号◆choice◆译文、◆C编号◆msg◆译文（编号是 8 位十六进制）",
            "a ◆ line must be ◆A<id>◆text, ◆B<id>◆choice◆text or ◆C<id>◆msg◆text (the id is 8 hex digits)"
        )
        .to_owned()
    })
}

/// 一份文本里的全部 ◆ 行：(行号, 行)。坏行报行号。
fn lines_of(source: &str) -> Result<Vec<(usize, Line)>> {
    let mut out = Vec::new();
    for (n, line) in source.lines().enumerate() {
        let line = line.strip_prefix('\u{FEFF}').unwrap_or(line);
        if let Some(l) = parse_line(line).with_context(|| trf!("第 {} 行“{line}”", "line {} \"{line}\"", n + 1))? {
            out.push((n + 1, l));
        }
    }
    Ok(out)
}

/// 导入结果统计。
#[derive(Debug, Default, Clone, Copy)]
pub struct Applied {
    pub names: usize,
    pub choices: usize,
    pub bodies: usize,
}

/// 把 ◆ 行写进 `texts`。坏行、编号超出范围、分支标记不匹配、同一编号写了两种译文都报错（列出行号），不改 `texts`。
pub fn apply(texts: &mut Texts, msg: &MessageFile, source: &str) -> Result<Applied> {
    let mut stats = Applied::default();
    let mut now = texts.clone();
    let branches = branches(msg);
    let mut seen: HashMap<(char, usize), (usize, String)> = HashMap::new();
    let mut bad: Vec<String> = Vec::new();
    for (n, line) in lines_of(source)? {
        if line.tag == "name" {
            continue;
        }
        let mut text = line.text.as_str();
        if line.kind == 'C'
            && let Some(b) = branches.get(&line.index)
        {
            match text.strip_prefix(b.as_str()).and_then(|t| t.strip_prefix('◆')) {
                Some(t) => text = t,
                None => {
                    bad.push(trf!(
                        "第 {n} 行：C{:08X} 是分支正文，应写成 ◆msg◆{b}◆译文",
                        "line {n}: C{:08X} is a branch text; write ◆msg◆{b}◆text",
                        line.index
                    ));
                    continue;
                }
            }
        }
        let value = unescape(text);
        if let Some((first, old)) = seen.get(&(line.kind, line.index))
            && *old != value
        {
            bad.push(trf!("第 {n} 行：{}{:08X} 和第 {first} 行的译文不同", "line {n}: {}{:08X} differs from line {first}", line.kind, line.index));
            continue;
        }
        let slot = match line.kind {
            'A' => now.names.get_mut(line.index).map(|s| (s, &mut stats.names)),
            'B' => now.choices.get_mut(line.index).map(|s| (s, &mut stats.choices)),
            _ => now.bodies.get_mut(line.index).map(|s| (s, &mut stats.bodies)),
        };
        match slot {
            Some((s, count)) => {
                s.clone_from(&value);
                *count += 1;
            }
            None => bad.push(trf!("第 {n} 行：编号 {}{:08X} 超出范围", "line {n}: id {}{:08X} is out of range", line.kind, line.index)),
        }
        seen.entry((line.kind, line.index)).or_insert((n, value));
    }
    if !bad.is_empty() {
        let shown: Vec<&str> = bad.iter().take(20).map(String::as_str).collect();
        bail!(
            "{}",
            tr!(
                format!("{} 行译文不匹配这个 message.dat（不是同一版本？）：\n  {}", bad.len(), shown.join("\n  ")),
                format!(
                    "{} {} {} not fit this message.dat (different version?):\n  {}",
                    bad.len(),
                    vnab_core::log::noun(bad.len(), "translation lines"),
                    vnab_core::log::verb(bad.len(), "does", "do"),
                    shown.join("\n  ")
                )
            )
        );
    }
    *texts = now;
    Ok(stats)
}

/// 说话人名整个由占位符组成（`[FirstName]` 这种玩家自己起的名字，引擎显示时才从变量里取）。
pub fn is_variable_name(name: &str, ph: &Placeholders) -> bool {
    let mut rest = name;
    while !rest.is_empty() {
        match ph.items.iter().find(|(n, _)| !n.is_empty() && rest.starts_with(n.as_str())) {
            Some((n, _)) => rest = &rest[n.len()..],
            None => return false,
        }
    }
    !name.is_empty()
}

/// 变量说话人（见 [`is_variable_name`]）在 ◆ 行里被改了的：改回原样，返回提醒。名字是运行时取的，改了也没用，
/// 写回去反而把控制码弄丢。要改显示的名字是改默认人名（params.dat）或游戏里的起名画面。
pub fn keep_variable_names(texts: &mut Texts, original: &Texts, ph: &Placeholders) -> Vec<String> {
    let mut notes = Vec::new();
    for (i, (now, old)) in texts.names.iter_mut().zip(&original.names).enumerate() {
        if now != old && is_variable_name(old, ph) {
            notes.push(trf!(
                "A{i:08X}：说话人 {old} 是变量（玩家起的名字，显示时才取），改成“{now}”不会写回",
                "A{i:08X}: speaker {old} is a variable (the player-chosen name, filled in at run time); the change to \"{now}\" is not written back"
            ));
            now.clone_from(old);
        }
    }
    notes
}

// ---------------------------------------------------------------- 按脚本拆分

/// 每个脚本用到的正文和选项（按出现顺序）。
#[derive(Debug, Clone, Default)]
pub struct ScriptUse {
    pub file: String,
    /// `Ok(正文)` 或 `Err(选项组)`，按脚本中出现的顺序。
    pub items: Vec<std::result::Result<usize, Vec<usize>>>,
}

#[derive(Debug, Clone, Default)]
pub struct SplitStats {
    pub scripts: usize,
    pub shared: usize,
    pub orphan: usize,
    /// 没有可翻译文字、没出文件的脚本（它们的拆分文件名）。
    pub empty: Vec<String>,
}

/// 按脚本拆分：每个脚本一个文件，只出现在一个脚本里的正文、选项放进该脚本，被多个脚本引用的放进
/// `_shared.txt`，没被引用的正文放进 `_orphan.txt`，另有 `_names.txt`、`_commands.txt`。
/// 返回 (文件名, 内容) 列表。
pub fn split(msg: &MessageFile, texts: &Texts, uses: &[ScriptUse]) -> (Vec<(String, String)>, SplitStats) {
    let w = BlockWriter::new(msg, texts);
    let mut owners: BTreeMap<usize, Vec<&str>> = BTreeMap::new();
    for u in uses {
        let mut seen = std::collections::HashSet::new();
        for item in &u.items {
            if let Ok(b) = item
                && seen.insert(*b)
            {
                owners.entry(*b).or_default().push(&u.file);
            }
        }
    }
    let shared: Vec<usize> = owners.iter().filter(|(_, o)| o.len() > 1).map(|(&b, _)| b).collect();
    let shared_set: std::collections::HashSet<usize> = shared.iter().copied().collect();
    // 几个脚本共用的选项也只写一份（各写一份的话合并时会有两种译文）。
    let mut choice_owners: BTreeMap<usize, Vec<&str>> = BTreeMap::new();
    for u in uses {
        let used: std::collections::BTreeSet<usize> = u.items.iter().filter_map(|i| i.as_ref().err()).flatten().copied().collect();
        used.into_iter().for_each(|c| choice_owners.entry(c).or_default().push(&u.file));
    }
    choice_owners.retain(|_, o| o.len() > 1);
    let mut files = Vec::new();

    let mut names = String::new();
    section(&mut names, tr!("第 1 节：人名", "Section 1: Names"));
    (0..texts.names.len()).for_each(|i| w.name(&mut names, i));
    files.push(("_names.txt".to_owned(), names));
    files.push(("_commands.txt".to_owned(), commands(msg)));

    if !shared.is_empty() || !choice_owners.is_empty() {
        let mut out = trf!(
            "//!==================================================\n;! 共用对话：{}，共用选项：{}\n;! 这些条目被多个 .scr 脚本引用。\n//!==================================================\n\n",
            "//!==================================================\n;! Shared messages: {}, shared choices: {}\n;! These are referenced by multiple .scr files.\n//!==================================================\n\n",
            shared.len(),
            choice_owners.len()
        );
        for (&c, o) in &choice_owners {
            let _ = writeln!(out, "{}", trf!(";! B{c:08X} 共用于：{}", ";! B{c:08X} used by: {}", o.join(", ")));
            w.choice(&mut out, c);
        }
        for &b in &shared {
            let _ = writeln!(out, "{}", trf!(";! C{b:08X} 共用于：{}", ";! C{b:08X} used by: {}", owners[&b].join(", ")));
            w.body(&mut out, b);
        }
        files.push(("_shared.txt".to_owned(), out));
    }

    let mut stats = SplitStats { shared: shared.len(), ..Default::default() };
    // 已经用掉的文件名（不分大小写）：工作流文件、整份文本，以及前面的脚本。
    let mut used_names: std::collections::HashSet<String> = RESERVED.iter().map(|n| n.to_lowercase()).collect();
    for u in uses {
        let mut own = Vec::new();
        let mut seen = std::collections::HashSet::new();
        for item in &u.items {
            if let Ok(b) = item
                && !shared_set.contains(b)
                && seen.insert(*b)
            {
                own.push(*b);
            }
        }
        let choices: Vec<usize> = u.items.iter().filter_map(|i| i.as_ref().err()).flatten().copied().filter(|c| !choice_owners.contains_key(c)).collect();
        let choice_count = choices.len();
        // 没有要翻译的字（没有正文、选项，或者全是空白）：不出文件。
        let has_text = own.iter().any(|&b| texts.bodies.get(b).is_some_and(|t| !t.trim().is_empty()))
            || choices.iter().any(|&c| texts.choices.get(c).is_some_and(|t| !t.trim().is_empty()));
        let file = script_file_name(&u.file, &mut used_names);
        if !has_text {
            stats.empty.push(file);
            continue;
        }
        let mut out = trf!(
            "//!==================================================\n;! 来源脚本：{}\n;! 独有对话数：{}\n;! 选项数：{}\n;! 共用对话见 _shared.txt\n//!==================================================\n\n",
            "//!==================================================\n;! Dialogue from: {}\n;! Exclusive message count: {}\n;! Choice count: {}\n;! Shared messages are in _shared.txt\n//!==================================================\n\n",
            u.file,
            own.len(),
            choice_count
        );
        let mut written = std::collections::HashSet::new();
        let mut written_choices = std::collections::HashSet::new();
        for item in &u.items {
            match item {
                Ok(b) if !shared_set.contains(b) && written.insert(*b) => w.body(&mut out, *b),
                Err(group) => group.iter().filter(|c| !choice_owners.contains_key(c) && written_choices.insert(**c)).for_each(|&c| w.choice(&mut out, c)),
                _ => {}
            }
        }
        files.push((file, out));
        stats.scripts += 1;
    }

    let orphans: Vec<usize> = (0..texts.bodies.len()).filter(|b| !owners.contains_key(b)).collect();
    if !orphans.is_empty() {
        let mut out = format!(
            "//!==================================================\n;! Orphan messages: {}\n//!==================================================\n\n",
            orphans.len()
        );
        orphans.iter().for_each(|&b| w.body(&mut out, b));
        files.push(("_orphan.txt".to_owned(), out));
        stats.orphan = orphans.len();
    }
    (files, stats)
}

/// 拆分目录里不是脚本的文件名：工作流文件和 `msg export` / `msg merge` 的整份文本（拆分文件直接放在 `msg\` 下，和它们同一层）。
pub const RESERVED: [&str; 8] =
    ["_names.txt", "_commands.txt", "_shared.txt", "_orphan.txt", "_base_message.txt", "_map.toml", "message.txt", "message_fix.txt"];

/// 脚本的拆分文件名：`<脚本名去掉 .scr>.txt`；和别的文件撞名（不分大小写）时保留完整的成员名，再撞就加序号。
fn script_file_name(script: &str, used: &mut std::collections::HashSet<String>) -> String {
    let stem = script.rsplit_once('.').filter(|(_, e)| e.eq_ignore_ascii_case("scr")).map_or(script, |(s, _)| s);
    let mut name = format!("{}.txt", sanitize(stem));
    if used.contains(&name.to_lowercase()) {
        name = format!("{}.txt", sanitize(script));
    }
    let mut n = 2;
    while used.contains(&name.to_lowercase()) {
        name = format!("{} ({n}).txt", sanitize(script));
        n += 1;
    }
    used.insert(name.to_lowercase());
    name
}

/// 合并时要读的拆分文件：`dir` 下的 `.txt`，不含底本、整份文本和它们的 `_fix` 副本（以及 `skip` 里的文件，比如合并的输出）。
pub fn split_parts(dir: &std::path::Path, skip: &[&std::path::Path]) -> Result<Vec<std::path::PathBuf>> {
    let skip: Vec<String> = skip.iter().filter_map(|p| p.file_name()).map(|n| n.to_string_lossy().to_lowercase()).collect();
    Ok(crate::cmd::game::entries(dir)?
        .into_iter()
        .filter(|p| p.is_file() && p.extension().is_some_and(|x| x.eq_ignore_ascii_case("txt")))
        .filter(|p| {
            let name = p.file_name().unwrap_or_default().to_string_lossy().to_lowercase();
            !(name.starts_with("_base_message") || name == "message.txt" || name == "message_fix.txt" || skip.contains(&name))
        })
        .collect())
}

fn sanitize(name: &str) -> String {
    name.chars().map(|c| if "<>:\"/\\|?*".contains(c) || c.is_control() { '_' } else { c }).collect()
}

#[derive(Debug, Clone, Copy, Default)]
pub struct MergeStats {
    /// 改过的行（和底本不同）。
    pub changed: usize,
    /// 拆分文件里的 ◆ 行。
    pub collected: usize,
}

/// 把拆分文件的 ◆ 行合并回底本。`parts` 是 (文件名, 内容)。和底本相同的行当没改。
/// 坏行、底本里没有的行、两处改成不同译文的行都报错并列出来（不挑一个）。
pub fn merge(base: &str, parts: &[(String, String)]) -> Result<(String, MergeStats)> {
    type Key = (char, usize, &'static str);
    let key = |l: &Line| -> Key { (l.kind, l.index, l.tag) };
    let name = |k: &Key| if k.2.is_empty() { format!("◆{}{:08X}◆", k.0, k.1) } else { format!("◆{}{:08X}◆{}◆", k.0, k.1, k.2) };
    let originals: HashMap<Key, String> = lines_of(base).with_context(|| tr!("底本", "base text"))?.into_iter().map(|(_, l)| (key(&l), l.text)).collect();
    let mut changed: HashMap<Key, (String, String)> = HashMap::new();
    let mut stats = MergeStats::default();
    let mut bad: Vec<String> = Vec::new();
    for (file, text) in parts {
        for (n, l) in lines_of(text).with_context(|| file.clone())? {
            let k = key(&l);
            stats.collected += 1;
            let at = trf!("{file} 第 {n} 行 {}", "{file} line {n} {}", name(&k));
            match originals.get(&k) {
                None => bad.push(trf!("{at}：底本里没有", "{at}: not in the base text")),
                Some(old) if *old == l.text => {}
                Some(_) => match changed.get(&k) {
                    Some((other, from)) if *other != l.text => bad.push(trf!("{at}：和 {from} 的译文不同", "{at}: differs from {from}")),
                    Some(_) => {}
                    None => {
                        changed.insert(k, (l.text, at));
                    }
                },
            }
        }
    }
    if !bad.is_empty() {
        let shown: Vec<&str> = bad.iter().take(20).map(String::as_str).collect();
        bail!(
            "{}",
            tr!(
                format!("{} 行合并不了：\n  {}", bad.len(), shown.join("\n  ")),
                format!("{} {} cannot be merged:\n  {}", bad.len(), vnab_core::log::noun(bad.len(), "lines"), shown.join("\n  "))
            )
        );
    }
    stats.changed = changed.len();
    let mut out = String::with_capacity(base.len());
    for line in base.lines() {
        match parse_line(line)?.map(|l| key(&l)).and_then(|k| changed.get(&k).map(|(t, _)| format!("{}{t}", name(&k)))) {
            Some(new) => out.push_str(&new),
            None => out.push_str(line),
        }
        out.push('\n');
    }
    Ok((out, stats))
}

/// 读取 UTF-8 文本文件（容忍 BOM）。
pub fn read(path: &std::path::Path) -> Result<String> {
    crate::fsx::read_text(path).with_context(|| trf!("读取 {}", "Reading {}", path.display()))
}

/// 写 UTF-8 文本（带 BOM，记事本也能正确识别）。
pub fn write(path: &std::path::Path, text: &str) -> Result<()> {
    let mut bytes = Vec::with_capacity(text.len() + 3);
    bytes.extend(b"\xEF\xBB\xBF");
    bytes.extend(text.as_bytes());
    crate::fsx::write(path, &bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ph() -> Placeholders {
        Placeholders { items: vec![("[FirstName]".into(), vec![0xF0, 0x40]), ("[Surname]".into(), vec![0xF0, 0x41])] }
    }

    /// 名字整个是占位符的说话人是变量：改了不写回，只提醒；普通名字照常改。
    #[test]
    fn variable_speakers_are_not_written_back() {
        assert!(is_variable_name("[FirstName]", &ph()) && is_variable_name("[Surname][FirstName]", &ph()));
        assert!(!is_variable_name("碧桜", &ph()) && !is_variable_name("[FirstName]くん", &ph()) && !is_variable_name("", &ph()));
        let original = Texts { names: vec!["[FirstName]".into(), "碧桜".into()], choices: vec![], bodies: vec![] };
        let mut texts = original.clone();
        apply(&mut texts, &msg(&["a", "b"], &[]), "◆A00000000◆大地\n◆A00000001◆碧樱\n").unwrap();
        let notes = keep_variable_names(&mut texts, &original, &ph());
        assert_eq!(texts.names, ["[FirstName]", "碧樱"]);
        assert_eq!(notes.len(), 1);
    }

    /// 只有名字和正文的 message.dat；`commands` 是 (名字, 正文编号)。
    fn msg(names: &[&str], bodies: &[&str]) -> MessageFile {
        MessageFile {
            version: b"4.0".to_vec(),
            encrypted: 0,
            key: 0,
            names: names.iter().map(|s| s.as_bytes().to_vec()).collect(),
            choices: vec![b"yes".to_vec()],
            bodies: bodies.iter().map(|s| super::super::Body { text: s.as_bytes().to_vec(), voices: Vec::new(), extra: Vec::new() }).collect(),
            commands: Vec::new(),
            trailing: Vec::new(),
            legacy: None,
        }
    }

    fn texts(m: &MessageFile) -> Texts {
        Texts::decode(m, Codepage::Cp932, &ph())
    }

    /// 写坏的 ◆ 行、没有 msg 标签的 C 行、越界的编号、同一编号两种译文：报错（带行号），文本不动。
    #[test]
    fn bad_lines_are_errors() {
        let m = msg(&["a"], &["x", "y"]);
        let before = texts(&m);
        for (source, line) in [
            ("\n◆C0000001◆msg◆z", 2),
            ("◆C00000001◆z", 1),
            ("◆C00000001 msg◆z", 1),
            ("◆B00000000◆z", 1),
            ("◆D00000000◆z", 1),
            ("◆C000000+1◆msg◆z", 1),
            ("◆C00000009◆msg◆z", 1),
            ("◆A00000001◆z", 1),
            ("◆C00000001◆msg◆z\n◆C00000001◆msg◆w", 2),
        ] {
            let mut t = before.clone();
            let e = format!("{:#}", apply(&mut t, &m, source).unwrap_err());
            assert!(e.contains(&line.to_string()), "{source}: {e}");
            assert_eq!(t, before, "{source}");
        }
        // 只读的 name 行、注释、◇ 行不算；同样的译文写两遍可以。
        let mut t = before;
        let s = apply(&mut t, &m, "; 注释\n◇C00000001◇msg◇y\n◆C00000001◆name◆别的\n◆C00000001◆msg◆z\n◆C00000001◆msg◆z\n").unwrap();
        assert_eq!((t.bodies[1].as_str(), s.bodies), ("z", 2));
    }

    /// 正文开头恰好是标记的样子：不会被当标记剥掉；分支正文才有 branchNN，缺了报错。
    #[test]
    fn marks_are_not_guessed_from_text() {
        let mut m = msg(&["a"], &["branch01◆x", "msg◆y", "one", "two"]);
        m.commands = vec![super::super::Command { name: 0, bodies: vec![2, 3] }];
        let t = Texts {
            names: vec!["msg◆a".into()],
            choices: vec!["choice◆b".into()],
            bodies: vec!["branch01◆x".into(), "msg◆y".into(), "one".into(), "two".into()],
        };
        let out = export(&m, &t);
        assert!(out.contains("◆C00000002◆msg◆branch01◆one"));
        let mut back = Texts { names: vec![String::new()], choices: vec![String::new()], bodies: vec![String::new(); 4] };
        apply(&mut back, &m, &out).unwrap();
        assert_eq!(back, t);
        assert!(apply(&mut back, &m, "◆C00000002◆msg◆one").is_err());
        assert!(apply(&mut back, &m, "◆C00000002◆msg◆branch02◆one").is_err());
    }

    /// 合并：和底本相同的当没改；底本里没有的、两处改得不同的、坏行都报错。
    #[test]
    fn merge_reports_conflicts() {
        let base = "; 注释\n◇C00000000◇msg◇x\n◆C00000000◆msg◆x\n◆B00000000◆choice◆yes\n";
        let part = |n: &str, t: &str| (n.to_owned(), t.to_owned());
        let (out, s) =
            merge(base, &[part("a.txt", "◆C00000000◆msg◆x\n◆B00000000◆choice◆是\n"), part("b.txt", "◆C00000000◆msg◆译\n◆B00000000◆choice◆yes\n")]).unwrap();
        assert!(out.contains("◆C00000000◆msg◆译\n") && out.contains("◆B00000000◆choice◆是\n") && out.contains("◇C00000000◇msg◇x"));
        assert_eq!((s.changed, s.collected), (2, 4));
        let e = format!("{:#}", merge(base, &[part("a.txt", "◆B00000000◆choice◆是\n"), part("b.txt", "\n◆B00000000◆choice◆对\n")]).unwrap_err());
        assert!(e.contains("a.txt") && e.contains("b.txt") && e.contains('2'), "{e}");
        assert!(merge(base, &[part("a.txt", "◆C00000005◆msg◆译\n")]).is_err());
        let e = format!("{:#}", merge(base, &[part("a.txt", "◆C00000000◆mgs◆译\n")]).unwrap_err());
        assert!(e.contains("a.txt") && e.contains('1'), "{e}");
    }

    /// 几个脚本共用的选项只写进 _shared.txt 一份。
    #[test]
    fn shared_choices_are_written_once() {
        let m = msg(&["a"], &["x", "y"]);
        let uses =
            vec![ScriptUse { file: "A.scr".into(), items: vec![Ok(0), Err(vec![0])] }, ScriptUse { file: "B.scr".into(), items: vec![Ok(1), Err(vec![0])] }];
        let (files, _) = split(&m, &texts(&m), &uses);
        let with: Vec<&str> = files.iter().filter(|(_, t)| t.contains("◆B00000000◆")).map(|(n, _)| n.as_str()).collect();
        assert_eq!(with, ["_shared.txt"]);
    }

    /// 说话人的归属是 Command：几个不同的都列出来。
    #[test]
    fn all_speakers_are_listed() {
        let mut m = msg(&["a", "b"], &["x"]);
        m.commands = vec![
            super::super::Command { name: 0, bodies: vec![0] },
            super::super::Command { name: 1, bodies: vec![0] },
            super::super::Command { name: 0, bodies: vec![0] },
        ];
        assert_eq!(speakers(&m)[&0], [0, 1]);
        assert!(export(&m, &texts(&m)).contains("◇C00000000◇name◇a／b"));
        assert!(m.check_commands().is_ok());
        m.commands[0].bodies = vec![1];
        assert!(m.check_commands().is_err());
        assert!(m.bodies_of(-1).unwrap().is_empty() && m.bodies_of(3).is_err() && m.bodies_of(-2).is_err());
        assert!(m.choice_of(0).is_ok() && m.choice_of(1).is_err() && m.choice_of(-1).is_err());
    }

    /// 解出来编不回原字节（占位符、转义有歧义）会报错。
    #[test]
    fn verify_catches_ambiguity() {
        let m = msg(&["[FirstName]"], &["x"]);
        let t = texts(&m);
        assert!(t.verify(&m, Codepage::Cp932, &ph()).is_ok());
        let bad = Texts { names: vec!["[FirstName]".into()], ..t };
        assert!(bad.verify(&m, Codepage::Cp932, &ph()).is_err());
    }

    /// 拆分文件名：去掉 .scr；和工作流文件、整份文本或前面的脚本撞名（不分大小写）时用完整成员名，再撞加序号。
    #[test]
    fn split_file_names_avoid_collisions() {
        let mut used: std::collections::HashSet<String> = RESERVED.iter().map(|n| n.to_lowercase()).collect();
        assert_eq!(script_file_name("A0000　オープニング.scr", &mut used), "A0000　オープニング.txt");
        assert_eq!(script_file_name("Message.scr", &mut used), "Message.scr.txt");
        assert_eq!(script_file_name("a0000　オープニング", &mut used), "a0000　オープニング (2).txt");
        assert_eq!(script_file_name("sub\\x.scr", &mut used), "sub_x.txt");
    }

    /// 合并只读拆分文件：整份文本、底本、_fix 副本、输出不算。
    #[test]
    fn split_parts_skip_whole_text() {
        let dir = std::env::temp_dir().join(format!("vnab-params-split-parts-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        for f in ["A.txt", "_shared.txt", "_base_message.txt", "message.txt", "message_fix.txt", "merged.txt", "_map.toml"] {
            std::fs::write(dir.join(f), "").unwrap();
        }
        let got: Vec<String> =
            split_parts(&dir, &[&dir.join("merged.txt")]).unwrap().iter().map(|p| p.file_name().unwrap().to_string_lossy().into_owned()).collect();
        assert_eq!(got, ["A.txt", "_shared.txt"]);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
