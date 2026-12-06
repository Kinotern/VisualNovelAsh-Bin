//! 脚本里的字符串流到哪里去：一个字符串是给人看的文字、文件名、标签、内部编号，还是看不出来。
//!
//! 跨全部脚本的数据流，不看字符串长什么样：赋值、拼接（`LET` `STR` `VARACT` 等）、`GOSUB` 的形参（`$PSTR(n)`）、
//! 返回值（`$RSTR(n)`，最近一次 `GOSUB` 的），直到引擎命令的形参：
//!
//! | 去处 | 依据（`ysc.ybn` 的命令和形参） | 归类 |
//! |---|---|---|
//! | 显示的文字 | `_`、`DIALOG` 的 `STR`…、`CAPTION`、`MENU` / `TRAY` 的 `NAME`、`CGACT` 的 `SETSTR` 等 | [`Class::Text`] |
//! | 和正文比较的 | 正在显示的正文（`$TEXT`）一路传下去，和它 `==` / `!=` 的（人名、禁则的字等） | [`Class::Text`] |
//! | 文件名、标签、编号 | `FILE` 类、`GOSUB` / `GO` 的标签、`ID` 类 | [`Class::Keep`] |
//! | 当名字用的 | 整个和别的字符串（不是正文、不是空串）`==` / `!=` 的：两边要一直相同 | [`Class::Keep`] |
//! | 只在脚本里传递 | 没有流到外面 | [`Class::Keep`] |
//! | 别的命令、动态的调用 | — | [`Class::Unknown`] |
//!
//! 文件名、标签要原来的字节（引擎按字节找），当名字用的各处要一样，所以就算也显示（如出错信息、调试窗口里），仍是 [`Class::Keep`]；
//! 从字符串里取出一段再当文件名用的（正文里的外字）不算。取不到的流向都归到 [`Class::Unknown`]，不猜。
//!
//! 流程只按指令流：标签、`GO`、`IF` / `LOOP` 的跳转决定一条指令在哪些子程序里；返回值按调用处分开（不混在一起），
//! 只在一个子程序里用的变量不和别的调用混。

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};

use anyhow::{Context, Result};
use vnab_core::encoding::{self, Codepage};

use crate::asm;
use crate::expr::{self, Token};
use crate::script::{Arg, Script};
use crate::tables::{Commands, Label};
use crate::version::Version;

/// 一个字符串归哪类。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Class {
    /// 文件名、标签、内部用的名字：字节不能变。
    Keep,
    /// 给人看的文字。
    Text,
    /// 流到了看不懂的地方。
    Unknown,
}

/// 各类去处。
const TEXT: u8 = 1;
/// 整个流到文件名、标签、编号。
const NAME: u8 = 2;
const ESCAPE: u8 = 4;

/// 形参的个数（`PSTR`…`PSTR16`）。
const PARAMS: u8 = 16;

/// 命令的形参 → 去处；没有的不是字符串要去的地方。
fn sink(command: &str, param: &str) -> u8 {
    let base = param.trim_end_matches(|c: char| c.is_ascii_digit());
    match (command, base) {
        ("_" | "WORD", _) => TEXT,
        ("DIALOG", "STR" | "CAPTION" | "DEFSTR") | ("MENU" | "TRAY", "NAME") | ("WINDOW", "CAPTION") => TEXT,
        ("CGACT" | "FONTINFO", "SETSTR") | ("CLIPACT", "SET") | ("DEBUGLIST", "STR") => TEXT,
        ("FILEACT", "PARAM") | ("FONT", _) | ("PLUG" | "PRODUCT" | "REGINFO" | "EMOTE", _) | ("DIALOG", _) => ESCAPE,
        (_, "FILE" | "CGFILE" | "SOUNDFILE" | "MFILE" | "FOLDER") => NAME,
        (_, "ID" | "IDNO" | "RID" | "MID" | "TID" | "FID" | "CGID" | "MENUID" | "REGIONID" | "DRAGID" | "CODEC") => NAME,
        ("GO" | "GOSUB" | "TASK" | "LABELINFO", "#") => NAME,
        // 变量自己的操作在 `Builder::instruction` 里单独处理，这里的是它们的其余形参。
        ("VARACT" | "VARINFO" | "MATH" | "SAVE" | "LOAD" | "CSV" | "CSVINFO" | "FILEINFO" | "CGINFO" | "SOUNDINFO", _) => 0,
        _ => ESCAPE,
    }
}

/// 同一个变量的一处：下标、结点。
type Place = (Vec<Option<i64>>, u32);

/// 变量的一处用法：编号和下标（常量的才有值）；整个数组的没有下标。
type VarKey = (u16, Vec<Option<i64>>);

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum Key {
    Var(VarKey),
    /// （子程序, 第几个字符串形参）。
    Param(u32, u8),
    /// （子程序, 第几个字符串返回值）。
    Ret(u32, u8),
    /// （调用处, 第几个）。
    CallRet(u32, u8),
    /// 进子程序之前留下的返回值（子程序里还没有 GOSUB 就读）：（子程序, 第几个）。
    EntryRet(u32, u8),
    /// 不知道是哪次调用的返回值（动态调用的子程序一进来就读）。
    AnyRet(u8),
}

/// “最近一次 GOSUB”里的记号：子程序刚进来，是它的调用者之前的那次。
const ENTRY: u32 = 0x8000_0000;

/// 前后接的常量。
type Affix = (String, String);

#[derive(Debug, Clone)]
enum Kind {
    /// 整个流过去；前后只接了常量时有接的内容。
    Whole(Option<Affix>),
    /// 取出来的一段。
    Part,
    /// 传给子程序：调用处、第几个形参。
    Down(u32, u8, Option<Affix>),
    /// 返回到调用处。
    Up,
}

#[derive(Debug, Clone)]
struct Edge {
    to: u32,
    kind: Kind,
}

#[derive(Debug, Default)]
struct Node {
    edges: Vec<Edge>,
    /// 整个流到的去处、取一段流到的去处。
    sinks: u8,
    /// 比较的另一边。
    compared: Vec<u32>,
    /// 和不是空串的常量比较。
    keyed: bool,
    /// 全局的：到这里就和调用的层次无关了。
    global: bool,
}

/// 一次调用。
#[derive(Debug, Clone)]
pub struct Site {
    pub label: String,
    func: u32,
    /// 整数形参的常量。
    pub ints: BTreeMap<u8, i64>,
}

/// 一个形参最后到了框架的哪个接口：调用处，前后接的常量。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Target {
    pub site: u32,
    pub param: u8,
    pub prefix: String,
    pub suffix: String,
}

/// 从哪里开始走：结点、是不是取出来的一段、是不是已经进了子程序。
type Start = (u32, bool, bool);

/// 分析的结果。
#[derive(Debug, Default)]
pub struct Flow {
    nodes: Vec<Node>,
    sites: Vec<Site>,
    /// 标签 → 子程序。
    funcs: HashMap<String, u32>,
    params: HashMap<(u32, u8), u32>,
    /// 子程序：形参 → 返回值（取一段的是 true）。
    passes: HashMap<u32, BTreeSet<(u8, u8, bool)>>,
    call_returns: HashMap<u32, Vec<(u8, u32)>>,
    any_returns: HashMap<u8, u32>,
    /// 写的地方不止一处的变量结点。
    rewritten: HashSet<u32>,
    /// （脚本, 参数序号, 第几个字符串）→ 归类；没有的是 [`Class::Keep`]。
    classes: HashMap<(u32, usize, usize), Class>,
    /// 里面有正文的子程序。
    speaks: HashSet<u32>,
    /// 子程序 → 它调用的（[`u32::MAX`] = 动态的，不知道是谁）。
    callees: HashMap<u32, BTreeSet<u32>>,
}

/// 表达式的一块：字符串常量（第几个）、变量、其他。
#[derive(Debug, Clone)]
enum Piece {
    Literal(usize, String),
    Var(VarKey),
    Other,
}

/// 表达式里的比较：两边各是什么。
type Comparison = (Vec<Piece>, Vec<Piece>);

/// 一个表达式：结果（拼接的各块），和里面的比较。记号串不对的是 None。
fn evaluate(ts: &[Token<'_>], cp: Codepage) -> Option<(Vec<Piece>, Vec<Comparison>)> {
    struct Open {
        id: u16,
        base: usize,
        index: Vec<Option<i64>>,
    }
    // 栈里的一项：各块，是不是整数常量。
    let mut stack: Vec<(Vec<Piece>, Option<i64>)> = Vec::new();
    let mut open: Vec<Open> = Vec::new();
    let mut compared = Vec::new();
    let mut literals = 0;
    let id = |d: &[u8]| match d {
        [_, lo, hi] => Some(u16::from_le_bytes([*lo, *hi])),
        _ => None,
    };
    let text = |d: &[u8]| d.first() != Some(&b'@');
    for t in ts {
        match t.code {
            b'M' => {
                let s = expr::string_bytes(t.data, cp).map_or_else(String::new, |b| encoding::decode(&b, cp));
                stack.push((vec![Piece::Literal(literals, s)], None));
                literals += 1;
            }
            b'B' | b'W' | b'I' | b'L' => stack.push((Vec::new(), expr::integer(t))),
            b'F' => stack.push((Vec::new(), None)),
            b'H' | b'v' => {
                let v = id(t.data)?;
                stack.push((if text(t.data) { vec![Piece::Var((v, Vec::new()))] } else { Vec::new() }, None));
            }
            b'V' => open.push(Open { id: id(t.data)?, base: stack.len(), index: vec![text(t.data).then_some(0)] }),
            b',' => {
                let o = open.last_mut()?;
                (stack.len() == o.base + 1).then_some(())?;
                o.index.push(stack.pop()?.1);
            }
            b')' => {
                let mut o = open.pop()?;
                (stack.len() == o.base + 1).then_some(())?;
                o.index.push(stack.pop()?.1);
                let is_text = o.index.remove(0).is_some();
                stack.push((if is_text { vec![Piece::Var((o.id, o.index))] } else { Vec::new() }, None));
            }
            b'+' => {
                let ((r, _), (mut l, _)) = (stack.pop()?, stack.pop()?);
                l.extend(r);
                stack.push((l, None));
            }
            b'=' | b'!' | b'<' | b'>' | b'S' | b'Z' => {
                let ((r, _), (l, _)) = (stack.pop()?, stack.pop()?);
                if !l.is_empty() && !r.is_empty() {
                    compared.push((l, r));
                }
                stack.push((Vec::new(), None));
            }
            b'-' | b'*' | b'/' | b'%' | b'&' | b'|' | b'A' | b'O' | b'^' => {
                stack.pop()?;
                stack.pop()?;
                stack.push((Vec::new(), None));
            }
            b'R' => {
                let (_, n) = stack.pop()?;
                stack.push((Vec::new(), n.and_then(i64::checked_neg)));
            }
            b's' => {
                stack.pop()?;
                stack.push((vec![Piece::Other], None));
            }
            b'i' => {
                stack.pop()?;
                stack.push((Vec::new(), None));
            }
            _ => return None,
        }
    }
    let [(pieces, _)] = stack.as_slice() else { return None };
    open.is_empty().then(|| (pieces.clone(), compared))
}

/// 一串块里某一块前后接的：都是常量才有。
fn affix(pieces: &[Piece], at: usize) -> Option<Affix> {
    let join = |list: &[Piece]| -> Option<String> {
        list.iter()
            .map(|p| match p {
                Piece::Literal(_, s) => Some(s.as_str()),
                _ => None,
            })
            .collect()
    };
    Some((join(pieces.get(..at)?)?, join(pieces.get(at + 1..)?)?))
}

/// 按标签分开的一段指令。
struct Block {
    script: usize,
    start: usize,
    next: Vec<usize>,
    /// 包含这一段的子程序。
    funcs: Vec<u32>,
}

/// 还没有归类的字符串常量。
struct Literal {
    place: (u32, usize, usize),
    starts: Vec<Start>,
    /// 传给了哪次调用的第几个形参：经过子程序返回的也要走。
    calls: Vec<(u32, u8)>,
    sinks: u8,
    compared: Vec<u32>,
}

struct Builder<'a> {
    scripts: &'a [(u32, &'a Script)],
    commands: &'a Commands,
    version: &'a Version,
    cp: Codepage,
    flow: Flow,
    keys: HashMap<Key, u32>,
    blocks: Vec<Block>,
    /// 脚本、指令 → 段。
    block_of: Vec<Vec<usize>>,
    /// 标签 → 段。
    label_block: HashMap<&'a str, usize>,
    literals: Vec<Literal>,
    /// 变量出现在哪些段、写了几处。
    seen: HashMap<u16, BTreeSet<usize>>,
    writes: HashMap<VarKey, usize>,
    returns: HashMap<u32, BTreeSet<(u8, u32)>>,
}

/// 形参名的序号（`PSTR` 是 1，`PSTR3` 是 3）。
fn ordinal(name: &str, base: &str) -> Option<u8> {
    match name.strip_prefix(base)? {
        "" => Some(1),
        n => n.parse().ok(),
    }
}

/// 一条指令的表达式参数：(第几个, 形参名, 数据)。
fn expressions<'s>(s: &'s Script, commands: &'s Commands, op: u8, args: &'s [Arg]) -> Result<Vec<(usize, &'s str, &'s [u8])>> {
    let name = commands.name(op).unwrap_or_default();
    let mut out = Vec::new();
    for (k, a) in args.iter().enumerate().filter(|(k, a)| asm::has_data(name, *k, a)) {
        let v = s.value(a).context(tr!("参数的数据越界", "argument data out of range"))?;
        let p = u8::try_from(a.id).ok().and_then(|id| commands.param(op, id)).map(|p| p.name.as_str()).unwrap_or_default();
        out.push((k, p, v));
    }
    Ok(out)
}

/// 常量字符串。
fn literal(v: &[u8], cp: Codepage) -> Option<String> {
    expr::constant(v, cp).map(|b| encoding::decode(&b, cp))
}

impl<'a> Builder<'a> {
    fn node(&mut self, key: Key) -> u32 {
        if let Some(n) = self.keys.get(&key) {
            return *n;
        }
        let n = self.flow.nodes.len() as u32;
        match &key {
            Key::Param(f, k) => {
                self.flow.params.insert((*f, *k), n);
            }
            Key::CallRet(c, k) => self.flow.call_returns.entry(*c).or_default().push((*k, n)),
            Key::AnyRet(k) => {
                self.flow.any_returns.insert(*k, n);
            }
            Key::Ret(f, k) => {
                self.returns.entry(*f).or_default().insert((*k, n));
            }
            Key::Var(_) | Key::EntryRet(..) => {}
        }
        self.keys.insert(key, n);
        self.flow.nodes.push(Node::default());
        n
    }

    fn edge(&mut self, from: u32, to: u32, kind: Kind) {
        if let Some(n) = self.flow.nodes.get_mut(from as usize) {
            n.edges.push(Edge { to, kind });
        }
    }

    /// 分段、段之间的流向、子程序。
    fn split(&mut self, labels: &'a [Label]) -> Result<()> {
        let index: HashMap<u32, usize> = self.scripts.iter().enumerate().map(|(k, (id, _))| (*id, k)).collect();
        let mut at: Vec<BTreeSet<usize>> = self.scripts.iter().map(|_| BTreeSet::from([0])).collect();
        for l in labels {
            if let Some(k) = index.get(&u32::from(l.script)) {
                at.get_mut(*k).context("script")?.insert(l.instruction as usize);
            }
        }
        let mut first: HashMap<(usize, usize), usize> = HashMap::new();
        for (k, (_, s)) in self.scripts.iter().enumerate() {
            let mut of = vec![0; s.insts.len() + 1];
            let mut starts = at.get(k).into_iter().flatten().copied().peekable();
            while let Some(start) = starts.next() {
                let b = self.blocks.len();
                first.insert((k, start), b);
                self.blocks.push(Block { script: k, start, next: Vec::new(), funcs: Vec::new() });
                let end = starts.peek().copied().unwrap_or(of.len()).min(of.len());
                if let Some(slice) = of.get_mut(start..end) {
                    slice.fill(b);
                }
            }
            self.block_of.push(of);
        }
        for l in labels {
            if let Some(b) = index.get(&u32::from(l.script)).and_then(|k| first.get(&(*k, l.instruction as usize))) {
                self.label_block.insert(l.name.as_str(), *b);
            }
        }
        // 段之间的流向。
        let (mut went, mut called) = (HashSet::new(), HashSet::new());
        for (k, (_, s)) in self.scripts.iter().enumerate() {
            let of = self.block_of.get(k).context("script")?;
            for (n, i, _, args) in s.each() {
                let name = self.commands.name(i.op).unwrap_or_default();
                let here = *of.get(n).context("inst")?;
                let label = args.first().and_then(|a| s.value(a)).and_then(|v| literal(v, self.cp));
                let mut to: Vec<usize> = Vec::new();
                if name == "GO" {
                    if let Some(l) = &label {
                        to.extend(self.label_block.get(l.as_str()));
                        went.insert(l.clone());
                    }
                } else {
                    if name == "GOSUB" {
                        called.extend(label);
                    }
                    to.extend(successors(name, n, args).filter_map(|x| of.get(x)));
                }
                let b = self.blocks.get_mut(here).context("block")?;
                for t in to {
                    if t != here && !b.next.contains(&t) {
                        b.next.push(t);
                    }
                }
            }
        }
        // 子程序：有人 GOSUB 的，和没有人直接 GO 的（可能是动态调用的）。
        for l in labels {
            if called.contains(&l.name) || !went.contains(&l.name) {
                let f = self.flow.funcs.len() as u32;
                self.flow.funcs.insert(l.name.clone(), f);
            }
        }
        for (name, f) in &self.flow.funcs {
            let Some(start) = self.label_block.get(name.as_str()) else { continue };
            let mut seen = HashSet::from([*start]);
            let mut todo = vec![*start];
            while let Some(b) = todo.pop() {
                let block = self.blocks.get_mut(b).context("block")?;
                block.funcs.push(*f);
                todo.extend(block.next.iter().filter(|n| seen.insert(**n)));
            }
        }
        self.blocks.iter_mut().for_each(|b| b.funcs.sort_unstable());
        Ok(())
    }

    /// 登记一个脚本里的调用处：指令 → 调用处。
    fn sites(&mut self, s: &Script) -> Result<HashMap<usize, u32>> {
        let mut sites = HashMap::new();
        for (n, i, _, args) in s.each() {
            if self.commands.name(i.op) != Some("GOSUB") {
                continue;
            }
            let mut site = Site { label: String::new(), func: u32::MAX, ints: BTreeMap::new() };
            for (j, p, v) in expressions(s, self.commands, i.op, args)? {
                if j == 0 {
                    site.label = literal(v, self.cp).unwrap_or_default();
                } else if let (Some(n), Some(x)) = (ordinal(p, "PINT"), expr::constant_int(v)) {
                    site.ints.insert(n, x);
                }
            }
            site.func = self.flow.funcs.get(&site.label).copied().unwrap_or(u32::MAX);
            sites.insert(n, self.flow.sites.len() as u32);
            self.flow.sites.push(site);
        }
        Ok(sites)
    }

    /// 基本块粒度的最近一次 GOSUB 数据流（[`ENTRY`] 加子程序 = 子程序刚进来）。
    fn last_calls(&self, sites: &[HashMap<usize, u32>], task: &vnab_core::Task) -> Result<LastCalls> {
        let mut label_starts: Vec<Vec<usize>> = vec![Vec::new(); self.scripts.len()];
        for b in &self.blocks {
            if let Some(list) = label_starts.get_mut(b.script) {
                list.push(b.start);
            }
        }
        let mut num_bb = 0usize;
        let mut inst_bb: Vec<Vec<usize>> = Vec::with_capacity(self.scripts.len());
        let mut bb_next: Vec<Vec<usize>> = Vec::new();
        let mut bb_last_gosub: Vec<Option<u32>> = Vec::new();
        let mut site_prev: Vec<Option<u32>> = vec![None; self.flow.sites.len()];
        let mut site_bb: Vec<usize> = vec![0; self.flow.sites.len()];
        // 先为每个脚本切分基本块（起点包含 0、标签块起点、跳转目标以及分支/终止指令后的下一条）。
        let mut script_leaders: Vec<Vec<bool>> = Vec::with_capacity(self.scripts.len());
        for (k, (_, s)) in self.scripts.iter().enumerate() {
            task.check()?;
            let len = s.insts.len();
            if len == 0 {
                inst_bb.push(Vec::new());
                script_leaders.push(Vec::new());
                continue;
            }
            let mut leaders = vec![false; len];
            leaders[0] = true;
            for &start in label_starts.get(k).into_iter().flatten() {
                if let Some(slot) = leaders.get_mut(start) {
                    *slot = true;
                }
            }
            for (n, i, _, args) in s.each() {
                let name = self.commands.name(i.op).unwrap_or_default();
                let stops = matches!(name, "GO" | "RETURN" | "RETURNBREAK" | "END");
                let mut has_jump = false;
                for (arg_idx, a) in args.iter().enumerate() {
                    if asm::is_jump(name, arg_idx, a) && a.len > 0 {
                        has_jump = true;
                        if let Some(slot) = leaders.get_mut(a.len as usize) {
                            *slot = true;
                        }
                    }
                }
                if (stops || has_jump)
                    && let Some(slot) = leaders.get_mut(n + 1)
                {
                    *slot = true;
                }
            }
            let mut of = vec![0usize; len];
            let sites_k = sites.get(k);
            let mut cur_bb = 0usize;
            let mut prev_gosub: Option<u32> = None;
            for n in 0..len {
                if leaders[n] {
                    cur_bb = num_bb;
                    num_bb += 1;
                    bb_next.push(Vec::new());
                    bb_last_gosub.push(None);
                    prev_gosub = None;
                }
                of[n] = cur_bb;
                if let Some(&c) = sites_k.and_then(|m| m.get(&n)) {
                    if let Some(slot) = site_prev.get_mut(c as usize) {
                        *slot = prev_gosub;
                    }
                    if let Some(slot) = site_bb.get_mut(c as usize) {
                        *slot = cur_bb;
                    }
                    prev_gosub = Some(c);
                    if let Some(slot) = bb_last_gosub.get_mut(cur_bb) {
                        *slot = Some(c);
                    }
                }
            }
            inst_bb.push(of);
            script_leaders.push(leaders);
        }
        // 基本块的后继仅由块末指令决定。
        for (k, (_, s)) in self.scripts.iter().enumerate() {
            task.check()?;
            let len = s.insts.len();
            let Some(leaders) = script_leaders.get(k) else { continue };
            let Some(of_k) = inst_bb.get(k) else { continue };
            for (n, i, _, args) in s.each() {
                if n + 1 < len && !leaders[n + 1] {
                    continue;
                }
                let bb = of_k[n];
                let name = self.commands.name(i.op).unwrap_or_default();
                let mut push_edge = |target_bb: usize| {
                    if let Some(list) = bb_next.get_mut(bb)
                        && !list.contains(&target_bb)
                    {
                        list.push(target_bb);
                    }
                };
                for x in successors(name, n, args) {
                    if let Some(&target_bb) = of_k.get(x) {
                        push_edge(target_bb);
                    }
                }
                if name == "GO"
                    && let Some(l) = args.first().and_then(|a| s.value(a)).and_then(|v| literal(v, self.cp))
                    && let Some(b) = self.label_block.get(l.as_str()).and_then(|b| self.blocks.get(*b))
                    && let Some(&target_bb) = inst_bb.get(b.script).and_then(|v| v.get(b.start))
                {
                    push_edge(target_bb);
                }
            }
        }
        let mut bb_in: Vec<Vec<u32>> = vec![Vec::new(); num_bb];
        for (name, f) in &self.flow.funcs {
            if let Some(b) = self.label_block.get(name.as_str()).and_then(|b| self.blocks.get(*b))
                && let Some(&bb) = inst_bb.get(b.script).and_then(|v| v.get(b.start))
                && let Some(slot) = bb_in.get_mut(bb)
            {
                slot.push(ENTRY | *f);
            }
        }
        let mut queue: VecDeque<usize> = VecDeque::new();
        let mut in_queue = vec![false; num_bb];
        for bb in 0..num_bb {
            if !bb_in[bb].is_empty() {
                bb_in[bb].sort_unstable();
                bb_in[bb].dedup();
            }
            if bb_last_gosub[bb].is_some() || !bb_in[bb].is_empty() {
                in_queue[bb] = true;
                queue.push_back(bb);
            }
        }
        let mut steps = 0usize;
        while let Some(bb) = queue.pop_front() {
            steps = steps.wrapping_add(1);
            if steps.is_multiple_of(4096) {
                task.check()?;
            }
            in_queue[bb] = false;
            let single = bb_last_gosub[bb];
            if single.is_none() && bb_in[bb].is_empty() {
                continue;
            }
            for &succ in &bb_next[bb] {
                let grew = match single {
                    Some(c) => merge_sorted_into(&mut bb_in[succ], &[c]),
                    None if succ == bb => false,
                    None => {
                        if bb < succ {
                            let (left, right) = bb_in.split_at_mut(succ);
                            match (left.get(bb), right.first_mut()) {
                                (Some(src), Some(dst)) => merge_sorted_into(dst, src),
                                _ => false,
                            }
                        } else {
                            let (left, right) = bb_in.split_at_mut(bb);
                            match (left.get_mut(succ), right.first()) {
                                (Some(dst), Some(src)) => merge_sorted_into(dst, src),
                                _ => false,
                            }
                        }
                    }
                };
                if grew && bb_last_gosub[succ].is_none() && !in_queue[succ] {
                    in_queue[succ] = true;
                    queue.push_back(succ);
                }
            }
        }
        Ok(LastCalls { bb_in, inst_bb, site_prev, site_bb })
    }

    /// 变量用在这里，是哪些结点。
    fn places(&mut self, v: &VarKey, block: usize, calls: &[u32]) -> Vec<u32> {
        let index = |n: &Option<i64>| match n {
            Some(n) => u8::try_from(*n).into_iter().collect::<Vec<_>>(),
            None => (1..=PARAMS).collect(),
        };
        let (id, key) = v;
        if *id == self.version.pstr || *id == self.version.rstr {
            let ns = key.first().map_or_else(|| (1..=PARAMS).collect(), index);
            let mut out = Vec::new();
            if *id == self.version.pstr {
                let funcs = self.blocks.get(block).map(|b| b.funcs.clone()).unwrap_or_default();
                for f in funcs {
                    out.extend(ns.iter().map(|n| Key::Param(f, *n)));
                }
            } else {
                for c in calls {
                    out.extend(ns.iter().map(|n| if c & ENTRY != 0 { Key::EntryRet(c & !ENTRY, *n) } else { Key::CallRet(*c, *n) }));
                }
            }
            return out.into_iter().map(|k| self.node(k)).collect();
        }
        self.seen.entry(*id).or_default().insert(block);
        vec![self.node(Key::Var(v.clone()))]
    }

    /// 一个表达式流到 `to`（各结点、去处）；里面的比较也记下来。`place` 是（脚本, 参数序号）。
    fn expression(&mut self, v: &[u8], place: (u32, usize), block: usize, calls: &[u32], to: &Dest) {
        let Some(ts) = expr::tokens(v) else { return };
        let Some((pieces, compared)) = evaluate(&ts, self.cp) else {
            // 引擎自己也执行不了的（栈不对）：里面的字符串归看不懂。
            for m in 0..ts.iter().filter(|t| t.code == b'M').count() {
                self.literals.push(Literal { place: (place.0, place.1, m), starts: Vec::new(), calls: Vec::new(), sinks: ESCAPE, compared: Vec::new() });
            }
            return;
        };
        for (l, r) in compared {
            let mut sides: Vec<Vec<u32>> = Vec::new();
            for side in [&l, &r] {
                let mut nodes = Vec::new();
                for p in side {
                    if let Piece::Var(v) = p {
                        nodes.extend(self.places(v, block, calls));
                    }
                }
                sides.push(nodes);
            }
            let [a, b] = sides.as_slice() else { continue };
            for (x, y) in [(a, b), (b, a)] {
                for n in x {
                    if let Some(n) = self.flow.nodes.get_mut(*n as usize) {
                        n.compared.extend(y);
                    }
                }
            }
            for (side, other) in [(&l, b), (&r, a)] {
                for p in side {
                    if let Piece::Literal(m, text) = p {
                        for n in other.iter().filter(|_| !text.is_empty()) {
                            if let Some(n) = self.flow.nodes.get_mut(*n as usize) {
                                n.keyed = true;
                            }
                        }
                        self.literals.push(Literal { place: (place.0, place.1, *m), starts: Vec::new(), calls: Vec::new(), sinks: 0, compared: other.clone() });
                    }
                }
            }
        }
        for (at, p) in pieces.iter().enumerate() {
            let around = affix(&pieces, at);
            match p {
                Piece::Literal(m, _) => {
                    let starts = to.nodes.iter().map(|d| (*d, to.part, false)).chain(to.calls.iter().map(|(_, _, d)| (*d, to.part, true))).collect();
                    let calls = to.calls.iter().map(|(site, n, _)| (*site, *n)).collect();
                    self.literals.push(Literal { place: (place.0, place.1, *m), starts, calls, sinks: to.sinks, compared: Vec::new() });
                }
                Piece::Var(v) => {
                    for from in self.places(v, block, calls) {
                        for d in &to.nodes {
                            self.edge(from, *d, if to.part { Kind::Part } else { Kind::Whole(around.clone()) });
                        }
                        for (site, n, d) in &to.calls {
                            self.edge(from, *d, Kind::Down(*site, *n, around.clone()));
                        }
                        if let Some(x) = self.flow.nodes.get_mut(from as usize) {
                            x.sinks |= to.sinks;
                        }
                    }
                }
                Piece::Other => {}
            }
        }
    }

    /// 表达式是一个变量（赋值的目标）。
    fn target(&mut self, v: &[u8], block: usize, calls: &[u32]) -> Vec<u32> {
        let Some((pieces, _)) = expr::tokens(v).and_then(|t| evaluate(&t, self.cp)) else { return Vec::new() };
        let [Piece::Var(key)] = pieces.as_slice() else { return Vec::new() };
        *self.writes.entry(key.clone()).or_default() += 1;
        self.places(key, block, calls)
    }

    /// 一条指令的流向。
    #[allow(clippy::too_many_arguments)]
    fn one(&mut self, id: u32, s: &Script, (k, n, first): (usize, usize, usize), op: u8, args: &[Arg], calls: &[u32], site: Option<u32>) -> Result<()> {
        let name = self.commands.name(op).unwrap_or_default().to_owned();
        let block = *self.block_of.get(k).and_then(|b| b.get(n)).context("block")?;
        if name == "WORD" {
            let funcs = self.blocks.get(block).map(|b| b.funcs.clone()).unwrap_or_default();
            self.flow.speaks.extend(funcs);
            return Ok(());
        }
        let list: Vec<(usize, String, Vec<u8>)> = expressions(s, self.commands, op, args)
            .with_context(|| trf!("第 {n} 条指令（{name}）", "instruction {n} ({name})"))?
            .into_iter()
            .map(|(j, p, v)| (j, p.to_owned(), v.to_vec()))
            .collect();
        let declares = matches!(name.as_str(), "INT" | "FLT" | "STR" | "VAR")
            || ["G_", "S_", "F_"].iter().any(|p| name.strip_prefix(p).is_some_and(|r| ["INT", "FLT", "STR", "VAR"].iter().any(|t| r.starts_with(t))));
        if name == "LET" || declares {
            // 一个目标一个值（声明的可以没有值）。
            for pair in list.chunks(2) {
                let [(j0, _, d), rest @ ..] = pair else { continue };
                let nodes = self.target(d, block, calls);
                self.expression(d, (id, first + j0), block, calls, &Dest::default());
                if let [(j, _, v)] = rest {
                    self.expression(v, (id, first + j), block, calls, &Dest { nodes, ..Dest::default() });
                }
            }
            return Ok(());
        }
        if matches!(name.as_str(), "VARACT" | "VARINFO") {
            let dest = match list.iter().find(|x| x.1 == "LET") {
                Some((_, _, v)) => self.target(v, block, calls),
                None => Vec::new(),
            };
            let part = list.iter().any(|x| matches!(x.1.as_str(), "COPY" | "CUT" | "POS" | "LENGTH"));
            // 没有 LET 的就地改。
            if let (true, "VARACT", Some(set)) = (dest.is_empty(), name.as_str(), list.iter().find(|x| x.1 == "SET"))
                && list.iter().any(|x| !matches!(x.1.as_str(), "SET" | "DIMSIZE" | "LET"))
            {
                for n in self.target(&set.2, block, calls) {
                    self.edge(n, n, Kind::Part);
                }
            }
            for (j, p, v) in &list {
                let to = match p.as_str() {
                    "LET" => Dest::default(),
                    _ if name == "VARACT" => Dest { nodes: dest.clone(), part, ..Dest::default() },
                    _ => Dest::default(),
                };
                self.expression(v, (id, first + j), block, calls, &to);
            }
            // 在一个字符串里找另一个：两边互相比较。
            if let (Some(a), Some(b)) = (list.iter().find(|x| x.1 == "SET"), list.iter().find(|x| x.1 == "STR")) {
                self.search(&a.2, &b.2, (id, first + b.0), block, calls);
            }
            return Ok(());
        }
        // `PRODUCT COM=52` 只往 debuglog.txt 里写（555 版 exe 0x4592B0、494 版同）。
        let log = name == "PRODUCT" && list.iter().any(|x| x.1 == "COM" && expr::constant_int(&x.2) == Some(52));
        for (j, p, v) in &list {
            let place = (id, first + j);
            let to = match (name.as_str(), ordinal(p, "PSTR"), ordinal(p, "RSTR")) {
                ("GOSUB", Some(m), _) if *j > 0 => match site.and_then(|c| self.flow.sites.get(c as usize).map(|x| (c, x.func))) {
                    Some((c, f)) if f != u32::MAX => {
                        let d = self.node(Key::Param(f, m));
                        Dest { calls: vec![(c, m, d)], ..Dest::default() }
                    }
                    _ => Dest { sinks: ESCAPE, ..Dest::default() },
                },
                ("GOSUB", ..) if *j > 0 => Dest::default(),
                ("GOSUB", ..) => {
                    let callee = site.and_then(|c| self.flow.sites.get(c as usize)).map_or(u32::MAX, |x| x.func);
                    for f in self.blocks.get(block).map(|b| b.funcs.clone()).unwrap_or_default() {
                        self.flow.callees.entry(f).or_default().insert(callee);
                    }
                    Dest { sinks: NAME, ..Dest::default() }
                }
                ("RETURN", _, Some(m)) => {
                    let funcs = self.blocks.get(block).map(|b| b.funcs.clone()).unwrap_or_default();
                    let nodes = funcs.into_iter().map(|f| self.node(Key::Ret(f, m))).collect();
                    Dest { nodes, ..Dest::default() }
                }
                ("RETURN" | "IF" | "ELSE" | "LOOP", ..) => Dest::default(),
                ("GO", ..) => Dest { sinks: NAME, ..Dest::default() },
                ("TASK", ..) if p.starts_with('T') => Dest { sinks: ESCAPE, ..Dest::default() },
                _ if log => Dest::default(),
                _ => Dest { sinks: sink(&name, p), ..Dest::default() },
            };
            self.expression(v, place, block, calls, &to);
        }
        Ok(())
    }

    fn search(&mut self, whole: &[u8], part: &[u8], place: (u32, usize), block: usize, calls: &[u32]) {
        let mut sides: Vec<(Vec<u32>, Vec<usize>)> = Vec::new();
        for v in [whole, part] {
            let pieces = expr::tokens(v).and_then(|t| evaluate(&t, self.cp)).map(|x| x.0).unwrap_or_default();
            let (mut nodes, mut literals) = (Vec::new(), Vec::new());
            for p in &pieces {
                match p {
                    Piece::Var(k) => nodes.extend(self.places(k, block, calls)),
                    Piece::Literal(m, _) => literals.push(*m),
                    Piece::Other => {}
                }
            }
            sides.push((nodes, literals));
        }
        let [(a, _), (b, found)] = sides.as_slice() else { return };
        for (x, y) in [(a, b), (b, a)] {
            for n in x {
                if let Some(n) = self.flow.nodes.get_mut(*n as usize) {
                    n.compared.extend(y);
                }
            }
        }
        for m in found {
            self.literals.push(Literal { place: (place.0, place.1, *m), starts: Vec::new(), calls: Vec::new(), sinks: 0, compared: a.clone() });
        }
    }

    /// 进子程序之前留下的返回值：是各调用者那时的最近一次 GOSUB 的。
    fn entries(&mut self, state: &LastCalls, sites: &[HashMap<usize, u32>]) {
        let mut callers: HashMap<u32, Vec<u32>> = HashMap::new();
        for list in sites {
            for &c in list.values() {
                if let Some(s) = self.flow.sites.get(c as usize) {
                    callers.entry(s.func).or_default().push(c);
                }
            }
        }
        let mut todo: Vec<(u32, u8, u32)> = self.keys.iter().filter_map(|(k, n)| if let Key::EntryRet(f, m) = k { Some((*f, *m, *n)) } else { None }).collect();
        todo.sort_unstable();
        while let Some((f, m, node)) = todo.pop() {
            if let Some(x) = self.flow.nodes.get_mut(node as usize) {
                x.global = true;
            }
            let Some(list) = callers.get(&f) else {
                let any = self.node(Key::AnyRet(m));
                self.edge(any, node, Kind::Whole(None));
                continue;
            };
            let before: BTreeSet<u32> = list.iter().flat_map(|&c| state.before_site(c)).copied().collect();
            for c in before {
                let key = if c & ENTRY != 0 { Key::EntryRet(c & !ENTRY, m) } else { Key::CallRet(c, m) };
                let known = self.keys.contains_key(&key);
                let from = self.node(key);
                self.edge(from, node, Kind::Whole(None));
                if !known && c & ENTRY != 0 {
                    todo.push((c & !ENTRY, m, from));
                }
            }
        }
    }

    /// 同一个变量、下标可能重合的各处接起来；只在一个子程序里用的是局部的。
    fn connect(&mut self) {
        let mut by_id: BTreeMap<u16, Vec<Place>> = BTreeMap::new();
        for (key, n) in &self.keys {
            if let Key::Var((id, index)) = key {
                by_id.entry(*id).or_default().push((index.clone(), *n));
            }
        }
        let mut writes_by_id: HashMap<u16, HashMap<Vec<Option<i64>>, usize>> = HashMap::new();
        for ((id, idx), count) in std::mem::take(&mut self.writes) {
            writes_by_id.entry(id).or_default().insert(idx, count);
        }
        for (id, list) in &by_id {
            let blocks = self.seen.get(id);
            let mut owners = blocks.into_iter().flatten().filter_map(|b| self.blocks.get(*b)).map(|b| b.funcs.as_slice());
            let local = owners.next().is_some_and(|f| f.len() == 1 && owners.all(|g| g == f));
            for (_, n) in list {
                if let Some(x) = self.flow.nodes.get_mut(*n as usize) {
                    x.global = !local;
                }
            }
            let overlap =
                |a: &[Option<i64>], b: &[Option<i64>]| a.is_empty() || b.is_empty() || a.iter().zip(b).all(|(x, y)| x.is_none() || y.is_none() || x == y);
            let is_loose = |k: &[Option<i64>]| k.is_empty() || k.contains(&None);
            let loose: Vec<(usize, &Place)> = list.iter().enumerate().filter(|(_, (k, _))| is_loose(k)).collect();
            for &(_, (k, n)) in &loose {
                for (j, m) in list {
                    if *m != *n && overlap(k, j) {
                        self.edge(*n, *m, Kind::Whole(Some(Affix::default())));
                        // 另一头也是不定的，轮到它时再接。
                        if !is_loose(j) {
                            self.edge(*m, *n, Kind::Whole(Some(Affix::default())));
                        }
                    }
                }
            }
            // 写了不止一处的（含下标可能重合的）：预计算每个下标的写次数，具体下标只需叠加自身与不定下标。
            let id_writes = writes_by_id.get(id);
            let counts: Vec<usize> = list.iter().map(|(k, _)| id_writes.and_then(|w| w.get(k.as_slice())).copied().unwrap_or(0)).collect();
            let mut concrete_dim: Option<usize> = None;
            let mut same_concrete_dim = true;
            for (k, _) in list {
                if !is_loose(k) {
                    match concrete_dim {
                        None => concrete_dim = Some(k.len()),
                        Some(d) if d != k.len() => {
                            same_concrete_dim = false;
                            break;
                        }
                        _ => {}
                    }
                }
            }
            for (i, (k, n)) in list.iter().enumerate() {
                let count: usize = if !is_loose(k) && same_concrete_dim {
                    counts[i] + loose.iter().filter(|(_, (j, _))| overlap(k, j)).map(|&(li, _)| counts[li]).sum::<usize>()
                } else {
                    list.iter().enumerate().filter(|(_, (j, _))| overlap(k, j)).map(|(ji, _)| counts[ji]).sum()
                };
                if count > 1 {
                    self.flow.rewritten.insert(*n);
                }
            }
        }
        // 返回值 → 调用处。
        let ups: Vec<(u32, u8, u32)> = self.returns.iter().flat_map(|(f, l)| l.iter().map(move |(m, n)| (*f, *m, *n))).collect();
        let by_func: HashMap<u32, Vec<u32>> = self.flow.sites.iter().enumerate().fold(HashMap::new(), |mut m, (c, s)| {
            m.entry(s.func).or_insert_with(Vec::new).push(c as u32);
            m
        });
        for (f, m, n) in ups {
            let mut to: Vec<u32> = self.flow.any_returns.get(&m).copied().into_iter().collect();
            for c in by_func.get(&f).into_iter().flatten() {
                to.extend(self.flow.call_returns.get(c).into_iter().flatten().filter(|(k, _)| *k == m).map(|(_, x)| *x));
            }
            for t in to {
                self.edge(n, t, Kind::Up);
            }
        }
    }
}

/// 一个表达式流到哪里。
#[derive(Debug, Default)]
struct Dest {
    nodes: Vec<u32>,
    /// （调用处, 第几个形参, 形参的结点）。
    calls: Vec<(u32, u8, u32)>,
    sinks: u8,
    part: bool,
}

/// 指令之后可能执行的指令（`GO` 的去处在别处算）。
fn successors<'x>(name: &'x str, n: usize, args: &'x [Arg]) -> impl Iterator<Item = usize> + 'x {
    let stops = matches!(name, "GO" | "RETURN" | "RETURNBREAK" | "END");
    let jumps = args.iter().enumerate().filter(move |(k, a)| asm::is_jump(name, *k, a) && a.len > 0).map(|(_, a)| a.len as usize);
    (!stops).then_some(n + 1).into_iter().chain(jumps)
}

/// 基本块粒度的最近一次 `GOSUB` 结果。
struct LastCalls {
    bb_in: Vec<Vec<u32>>,
    inst_bb: Vec<Vec<usize>>,
    site_prev: Vec<Option<u32>>,
    site_bb: Vec<usize>,
}

impl LastCalls {
    fn before_site(&self, site: u32) -> &[u32] {
        if let Some(Some(prev)) = self.site_prev.get(site as usize) {
            return std::slice::from_ref(prev);
        }
        self.site_bb.get(site as usize).and_then(|&bb| self.bb_in.get(bb)).map(Vec::as_slice).unwrap_or_default()
    }
}

/// 将已排序去重的 `src` 合并进已排序去重的 `dst`；若有新增返回 `true`。
fn merge_sorted_into(dst: &mut Vec<u32>, src: &[u32]) -> bool {
    if src.is_empty() {
        return false;
    }
    if dst.is_empty() {
        dst.extend_from_slice(src);
        return true;
    }
    if let [x] = src {
        return match dst.binary_search(x) {
            Ok(_) => false,
            Err(at) => {
                dst.insert(at, *x);
                true
            }
        };
    }
    let (mut i, mut j) = (0usize, 0usize);
    let mut has_new = false;
    while j < src.len() {
        let s = src[j];
        while i < dst.len() && dst[i] < s {
            i += 1;
        }
        if i < dst.len() && dst[i] == s {
            i += 1;
            j += 1;
        } else {
            has_new = true;
            break;
        }
    }
    if !has_new {
        return false;
    }
    let mut merged = Vec::with_capacity(dst.len() + src.len());
    let (mut i, mut j) = (0usize, 0usize);
    while i < dst.len() && j < src.len() {
        match dst[i].cmp(&src[j]) {
            std::cmp::Ordering::Less => {
                merged.push(dst[i]);
                i += 1;
            }
            std::cmp::Ordering::Greater => {
                merged.push(src[j]);
                j += 1;
            }
            std::cmp::Ordering::Equal => {
                merged.push(dst[i]);
                i += 1;
                j += 1;
            }
        }
    }
    merged.extend_from_slice(&dst[i..]);
    merged.extend_from_slice(&src[j..]);
    *dst = merged;
    true
}

impl Flow {
    /// `scripts`：（脚本编号, 脚本）。
    pub fn build(scripts: &[(u32, &Script)], commands: &Commands, labels: &[Label], version: &Version, cp: Codepage) -> Result<Self> {
        Self::build_with_task(scripts, commands, labels, version, cp, &vnab_core::Task::silent())
    }

    /// 同 [`Self::build`]，支持在各分析阶段响应 [`vnab_core::Task`] 取消请求。
    pub fn build_with_task(
        scripts: &[(u32, &Script)], commands: &Commands, labels: &[Label], version: &Version, cp: Codepage, task: &vnab_core::Task,
    ) -> Result<Self> {
        task.check()?;
        let mut b = Builder {
            scripts,
            commands,
            version,
            cp,
            flow: Flow::default(),
            keys: HashMap::new(),
            blocks: Vec::new(),
            block_of: Vec::new(),
            label_block: HashMap::new(),
            literals: Vec::new(),
            seen: HashMap::new(),
            writes: HashMap::new(),
            returns: HashMap::new(),
        };
        b.split(labels)?;
        task.check()?;
        let sites: Vec<HashMap<usize, u32>> = scripts
            .iter()
            .map(|(_, s)| {
                task.check()?;
                b.sites(s)
            })
            .collect::<Result<_>>()?;
        let state = b.last_calls(&sites, task)?;
        for (k, (id, s)) in scripts.iter().enumerate() {
            task.check()?;
            let mut cur_bb: Option<usize> = None;
            let mut after_gosub: Option<u32> = None;
            for (n, i, first, args) in s.each() {
                let bb = state.inst_bb.get(k).and_then(|v| v.get(n)).copied();
                if bb != cur_bb {
                    cur_bb = bb;
                    after_gosub = None;
                }
                let calls: &[u32] = match &after_gosub {
                    Some(c) => std::slice::from_ref(c),
                    None => bb.and_then(|idx| state.bb_in.get(idx)).map(Vec::as_slice).unwrap_or_default(),
                };
                let site = sites.get(k).and_then(|s| s.get(&n)).copied();
                b.one(*id, s, (k, n, first), i.op, args, calls, site).with_context(|| trf!("脚本 {id}", "script {id}"))?;
                if site.is_some() {
                    after_gosub = site;
                }
            }
        }
        task.check()?;
        b.entries(&state, &sites);
        task.check()?;
        b.connect();
        let Builder { mut flow, literals, keys, returns, .. } = b;
        flow.summarize(&returns, task)?;
        let text: Vec<Start> =
            keys.iter().filter(|(k, _)| matches!(k, Key::Var((id, _)) if version.text.contains(id))).map(|(_, n)| (*n, false, false)).collect();
        flow.classify(&literals, &text, task)?;
        Ok(flow)
    }

    /// 紧凑序列化分析结果（仅保留 `class` / `speaks` / `site` / `targets` 查询所需的摘要数据）。
    pub(crate) fn to_cache_bytes(&self) -> Vec<u8> {
        let mut out = Vec::new();
        let push_str = |buf: &mut Vec<u8>, s: &str| {
            buf.extend_from_slice(&(s.len() as u64).to_le_bytes());
            buf.extend_from_slice(s.as_bytes());
        };
        out.extend_from_slice(&(self.nodes.len() as u64).to_le_bytes());
        let mut target_nodes: Vec<(u32, Vec<&Edge>)> = Vec::new();
        for (idx, node) in self.nodes.iter().enumerate() {
            let kept: Vec<&Edge> = node.edges.iter().filter(|e| matches!(e.kind, Kind::Whole(Some(_)) | Kind::Down(_, _, Some(_)))).collect();
            if !kept.is_empty() {
                target_nodes.push((idx as u32, kept));
            }
        }
        out.extend_from_slice(&(target_nodes.len() as u64).to_le_bytes());
        for (idx, edges) in target_nodes {
            out.extend_from_slice(&idx.to_le_bytes());
            out.extend_from_slice(&(edges.len() as u64).to_le_bytes());
            for e in edges {
                out.extend_from_slice(&e.to.to_le_bytes());
                match &e.kind {
                    Kind::Whole(Some((a, b))) => {
                        out.push(1);
                        push_str(&mut out, a);
                        push_str(&mut out, b);
                    }
                    Kind::Down(site, m, Some((a, b))) => {
                        out.push(2);
                        out.extend_from_slice(&site.to_le_bytes());
                        out.push(*m);
                        push_str(&mut out, a);
                        push_str(&mut out, b);
                    }
                    _ => {}
                }
            }
        }
        out.extend_from_slice(&(self.sites.len() as u64).to_le_bytes());
        for s in &self.sites {
            push_str(&mut out, &s.label);
            out.extend_from_slice(&s.func.to_le_bytes());
            out.extend_from_slice(&(s.ints.len() as u64).to_le_bytes());
            for (&k, &v) in &s.ints {
                out.push(k);
                out.extend_from_slice(&v.to_le_bytes());
            }
        }
        out.extend_from_slice(&(self.funcs.len() as u64).to_le_bytes());
        for (label, &f) in &self.funcs {
            push_str(&mut out, label);
            out.extend_from_slice(&f.to_le_bytes());
        }
        out.extend_from_slice(&(self.params.len() as u64).to_le_bytes());
        for (&(f, n), &node) in &self.params {
            out.extend_from_slice(&f.to_le_bytes());
            out.push(n);
            out.extend_from_slice(&node.to_le_bytes());
        }
        out.extend_from_slice(&(self.rewritten.len() as u64).to_le_bytes());
        for &n in &self.rewritten {
            out.extend_from_slice(&n.to_le_bytes());
        }
        out.extend_from_slice(&(self.classes.len() as u64).to_le_bytes());
        for (&(id, arg, m), &c) in &self.classes {
            out.extend_from_slice(&id.to_le_bytes());
            out.extend_from_slice(&(arg as u64).to_le_bytes());
            out.extend_from_slice(&(m as u64).to_le_bytes());
            out.push(match c {
                Class::Keep => 0,
                Class::Text => 1,
                Class::Unknown => 2,
            });
        }
        out.extend_from_slice(&(self.speaks.len() as u64).to_le_bytes());
        for &f in &self.speaks {
            out.extend_from_slice(&f.to_le_bytes());
        }
        out.extend_from_slice(&(self.callees.len() as u64).to_le_bytes());
        for (&f, list) in &self.callees {
            out.extend_from_slice(&f.to_le_bytes());
            out.extend_from_slice(&(list.len() as u64).to_le_bytes());
            for &c in list {
                out.extend_from_slice(&c.to_le_bytes());
            }
        }
        out
    }

    pub(crate) fn from_cache_bytes(mut raw: &[u8]) -> Option<Self> {
        let take_u8 = |r: &mut &[u8]| -> Option<u8> {
            let (&b, rest) = r.split_first()?;
            *r = rest;
            Some(b)
        };
        let take_u32 = |r: &mut &[u8]| -> Option<u32> {
            let (head, rest) = r.split_first_chunk::<4>()?;
            *r = rest;
            Some(u32::from_le_bytes(*head))
        };
        let take_u64 = |r: &mut &[u8]| -> Option<u64> {
            let (head, rest) = r.split_first_chunk::<8>()?;
            *r = rest;
            Some(u64::from_le_bytes(*head))
        };
        let take_i64 = |r: &mut &[u8]| -> Option<i64> {
            let (head, rest) = r.split_first_chunk::<8>()?;
            *r = rest;
            Some(i64::from_le_bytes(*head))
        };
        let take_str = |r: &mut &[u8]| -> Option<String> {
            let n = usize::try_from(take_u64(r)?).ok()?;
            if n > r.len() {
                return None;
            }
            let (head, rest) = r.split_at(n);
            *r = rest;
            std::str::from_utf8(head).ok().map(str::to_owned)
        };

        let node_count = usize::try_from(take_u64(&mut raw)?).ok()?;
        if node_count > (1 << 24) {
            return None;
        }
        let mut nodes: Vec<Node> = (0..node_count).map(|_| Node::default()).collect();
        let target_node_count = usize::try_from(take_u64(&mut raw)?).ok()?;
        for _ in 0..target_node_count {
            let idx = take_u32(&mut raw)? as usize;
            let node = nodes.get_mut(idx)?;
            let edge_count = usize::try_from(take_u64(&mut raw)?).ok()?;
            node.edges.reserve(edge_count.min(1 << 16));
            for _ in 0..edge_count {
                let to = take_u32(&mut raw)?;
                let kind = match take_u8(&mut raw)? {
                    1 => Kind::Whole(Some((take_str(&mut raw)?, take_str(&mut raw)?))),
                    2 => {
                        let site = take_u32(&mut raw)?;
                        let m = take_u8(&mut raw)?;
                        let a = take_str(&mut raw)?;
                        let b = take_str(&mut raw)?;
                        Kind::Down(site, m, Some((a, b)))
                    }
                    _ => return None,
                };
                node.edges.push(Edge { to, kind });
            }
        }
        let site_count = usize::try_from(take_u64(&mut raw)?).ok()?;
        let mut sites = Vec::with_capacity(site_count.min(1 << 20));
        for _ in 0..site_count {
            let label = take_str(&mut raw)?;
            let func = take_u32(&mut raw)?;
            let int_count = usize::try_from(take_u64(&mut raw)?).ok()?;
            let mut ints = BTreeMap::new();
            for _ in 0..int_count {
                let k = take_u8(&mut raw)?;
                let v = take_i64(&mut raw)?;
                ints.insert(k, v);
            }
            sites.push(Site { label, func, ints });
        }
        let func_count = usize::try_from(take_u64(&mut raw)?).ok()?;
        let mut funcs = HashMap::with_capacity(func_count.min(1 << 20));
        for _ in 0..func_count {
            let label = take_str(&mut raw)?;
            let f = take_u32(&mut raw)?;
            funcs.insert(label, f);
        }
        let param_count = usize::try_from(take_u64(&mut raw)?).ok()?;
        let mut params = HashMap::with_capacity(param_count.min(1 << 20));
        for _ in 0..param_count {
            let f = take_u32(&mut raw)?;
            let n = take_u8(&mut raw)?;
            let node = take_u32(&mut raw)?;
            params.insert((f, n), node);
        }
        let rewritten_count = usize::try_from(take_u64(&mut raw)?).ok()?;
        let mut rewritten = HashSet::with_capacity(rewritten_count.min(1 << 20));
        for _ in 0..rewritten_count {
            rewritten.insert(take_u32(&mut raw)?);
        }
        let class_count = usize::try_from(take_u64(&mut raw)?).ok()?;
        let mut classes = HashMap::with_capacity(class_count.min(1 << 20));
        for _ in 0..class_count {
            let id = take_u32(&mut raw)?;
            let arg = usize::try_from(take_u64(&mut raw)?).ok()?;
            let m = usize::try_from(take_u64(&mut raw)?).ok()?;
            let c = match take_u8(&mut raw)? {
                0 => Class::Keep,
                1 => Class::Text,
                2 => Class::Unknown,
                _ => return None,
            };
            classes.insert((id, arg, m), c);
        }
        let speaks_count = usize::try_from(take_u64(&mut raw)?).ok()?;
        let mut speaks = HashSet::with_capacity(speaks_count.min(1 << 20));
        for _ in 0..speaks_count {
            speaks.insert(take_u32(&mut raw)?);
        }
        let callee_count = usize::try_from(take_u64(&mut raw)?).ok()?;
        let mut callees = HashMap::with_capacity(callee_count.min(1 << 20));
        for _ in 0..callee_count {
            let f = take_u32(&mut raw)?;
            let len = usize::try_from(take_u64(&mut raw)?).ok()?;
            let mut set = BTreeSet::new();
            for _ in 0..len {
                set.insert(take_u32(&mut raw)?);
            }
            callees.insert(f, set);
        }
        raw.is_empty().then_some(Self {
            nodes,
            sites,
            funcs,
            params,
            passes: HashMap::new(),
            call_returns: HashMap::new(),
            any_returns: HashMap::new(),
            rewritten,
            classes,
            speaks,
            callees,
        })
    }

    /// 规范化 `(node, part, down)` 为 `0..4*V` 的状态编号（全局结点始终归并到 `down = false`）。
    fn canon_state(&self, n: u32, part: bool, down: bool) -> Option<usize> {
        let idx = n as usize;
        let node = self.nodes.get(idx)?;
        let down = down && !node.global;
        Some((idx << 2) | (usize::from(part) << 1) | usize::from(down))
    }

    /// 传给子程序第 `m` 个形参的东西，从这次调用返回到的目标 `(结点, 是否截断)`。
    fn for_each_through(&self, site: u32, m: u8, mut f: impl FnMut(u32, bool)) {
        let Some(func) = self.sites.get(site as usize).map(|s| s.func) else { return };
        let Some(passes) = self.passes.get(&func) else { return };
        for &(pm, r, cut) in passes {
            if pm != m {
                continue;
            }
            if let Some(crs) = self.call_returns.get(&site) {
                for &(k, x) in crs {
                    if k == r {
                        f(x, cut);
                    }
                }
            }
            if let Some(&x) = self.any_returns.get(&r) {
                f(x, cut);
            }
        }
    }

    /// 枚举规范状态 `u` 的全部出边目标规范状态。
    fn for_each_transition(&self, u: usize, mut f: impl FnMut(usize)) {
        let n = u >> 2;
        let part = (u & 2) != 0;
        let down = (u & 1) != 0;
        let Some(node) = self.nodes.get(n) else { return };
        let mut emit = |to: u32, p: bool, d: bool| {
            if let Some(v) = self.canon_state(to, p, d) {
                f(v);
            }
        };
        for e in &node.edges {
            match &e.kind {
                Kind::Whole(_) => emit(e.to, part, down),
                Kind::Part => emit(e.to, true, down),
                Kind::Up if !down => emit(e.to, part, false),
                Kind::Up => {}
                Kind::Down(site, m, _) => {
                    emit(e.to, part, true);
                    self.for_each_through(*site, *m, |x, cut| emit(x, part || cut, down));
                }
            }
        }
    }

    /// 子程序的形参传到返回值的关系（工作队列 + 动态反向调用者依赖表，只在被调摘要增长时重算受影响的形参）。
    fn summarize(&mut self, returns: &HashMap<u32, BTreeSet<(u8, u32)>>, task: &vnab_core::Task) -> Result<()> {
        let params: Vec<(u32, u8, u32)> = self.params.iter().filter(|((f, _), _)| returns.contains_key(f)).map(|((f, n), x)| (*f, *n, *x)).collect();
        let mut queue: VecDeque<usize> = (0..params.len()).collect();
        let mut in_queue = vec![true; params.len()];
        // `(callee_func, callee_param) -> 依赖它的 params 下标列表`。
        let mut waiters: HashMap<(u32, u8), Vec<usize>> = HashMap::new();
        let mut deps = Vec::new();
        let mut steps = 0usize;
        while let Some(idx) = queue.pop_front() {
            steps = steps.wrapping_add(1);
            if steps.is_multiple_of(512) {
                task.check()?;
            }
            in_queue[idx] = false;
            let (f, n, node) = params[idx];
            let Some(rets) = returns.get(&f) else { continue };
            deps.clear();
            let arrived = self.arrive(node, rets, &mut deps);
            for key in &deps {
                let list = waiters.entry(*key).or_default();
                if !list.contains(&idx) {
                    list.push(idx);
                }
            }
            let mut grew = false;
            for (m, cut) in arrived {
                grew |= self.passes.entry(f).or_default().insert((n, m, cut));
            }
            if grew && let Some(list) = waiters.get(&(f, n)) {
                for &w in list {
                    if !in_queue[w] {
                        in_queue[w] = true;
                        queue.push_back(w);
                    }
                }
            }
        }
        Ok(())
    }

    /// 从形参出发（在子程序里面）到了哪些返回值；带上是不是只剩一段，同时记录途经的 `(被调函数, 形参号)` 依赖。
    fn arrive(&self, node: u32, rets: &BTreeSet<(u8, u32)>, deps: &mut Vec<(u32, u8)>) -> Vec<(u8, bool)> {
        let mut seen: HashSet<(u32, bool)> = HashSet::new();
        let mut todo = vec![(node, false)];
        let mut out = Vec::new();
        while let Some((n, part)) = todo.pop() {
            let Some(x) = self.nodes.get(n as usize) else { continue };
            if !seen.insert((n, part)) {
                continue;
            }
            out.extend(rets.iter().filter(|(_, r)| *r == n).map(|(m, _)| (*m, part)));
            // 存进全局变量的由全局那边接着走。
            if x.global {
                continue;
            }
            for e in &x.edges {
                match &e.kind {
                    Kind::Whole(_) => todo.push((e.to, part)),
                    Kind::Part => todo.push((e.to, true)),
                    Kind::Up => {}
                    Kind::Down(site, m, _) => {
                        let Some(f) = self.sites.get(*site as usize).map(|s| s.func) else { continue };
                        deps.push((f, *m));
                        for (_, r, cut) in self.passes.get(&f).into_iter().flatten().filter(|(k, ..)| k == m) {
                            let here = self.call_returns.get(site).into_iter().flatten().filter(|(k, _)| k == r);
                            todo.extend(here.map(|(_, c)| (*c, part || *cut)));
                        }
                    }
                }
            }
        }
        out
    }

    /// 反向多比特 BFS 一次性求出全部 `4*V` 状态的 `(TEXT, NAME, ESCAPE)` 可达去处，再按每个常量的起点按位或合并。
    fn classify(&mut self, literals: &[Literal], text: &[Start], task: &vnab_core::Task) -> Result<()> {
        let n_nodes = self.nodes.len();
        let n_states = n_nodes * 4;
        // 1. 正向单遍求正文流到的结点集合 `shown`。
        let mut shown = vec![false; n_nodes];
        {
            let mut seen = vec![false; n_states];
            let mut todo: Vec<usize> = Vec::new();
            for &(n, part, down) in text {
                if let Some(s) = self.canon_state(n, part, down)
                    && !seen[s]
                {
                    seen[s] = true;
                    todo.push(s);
                }
            }
            let mut steps = 0usize;
            while let Some(u) = todo.pop() {
                steps = steps.wrapping_add(1);
                if steps.is_multiple_of(4096) {
                    task.check()?;
                }
                shown[u >> 2] = true;
                self.for_each_transition(u, |v| {
                    if let Some(slot) = seen.get_mut(v)
                        && !*slot
                    {
                        *slot = true;
                        todo.push(v);
                    }
                });
            }
        }
        task.check()?;
        // 2. 一次性预计算 `met`、`textual`、`named`（去重后按结点 O(1) 索引）。
        let mut met = vec![false; n_nodes];
        let mut textual = vec![false; n_nodes];
        for (n, node) in self.nodes.iter_mut().enumerate() {
            if node.compared.len() > 1 {
                node.compared.sort_unstable();
                node.compared.dedup();
            }
            let m = node.compared.iter().any(|&c| shown.get(c as usize).copied().unwrap_or(false));
            met[n] = m;
            textual[n] = shown[n] || m;
        }
        let mut named = vec![false; n_nodes];
        for (n, node) in self.nodes.iter().enumerate() {
            if !textual[n] {
                named[n] = node.keyed || node.compared.iter().any(|&c| !textual.get(c as usize).copied().unwrap_or(false));
            }
        }
        task.check()?;
        // 3. 构建 `4*V` 规范状态图的紧凑反向 CSR 邻接表（`through` 边一次性展开）。
        let mut rev_head = vec![0usize; n_states + 1];
        for u in 0..n_states {
            if u.is_multiple_of(4096) {
                task.check()?;
            }
            let n = u >> 2;
            let down = (u & 1) != 0;
            if down && self.nodes[n].global {
                continue;
            }
            self.for_each_transition(u, |v| {
                if let Some(slot) = rev_head.get_mut(v + 1) {
                    *slot += 1;
                }
            });
        }
        for i in 0..n_states {
            rev_head[i + 1] += rev_head[i];
        }
        let total_edges = rev_head[n_states];
        let mut rev_edges = vec![0u32; total_edges];
        let mut cursor = rev_head[..n_states].to_vec();
        for u in 0..n_states {
            if u.is_multiple_of(4096) {
                task.check()?;
            }
            let n = u >> 2;
            let down = (u & 1) != 0;
            if down && self.nodes[n].global {
                continue;
            }
            self.for_each_transition(u, |v| {
                if let Some(pos) = cursor.get_mut(v) {
                    if let Some(dst) = rev_edges.get_mut(*pos) {
                        *dst = u as u32;
                    }
                    *pos += 1;
                }
            });
        }
        task.check()?;
        // 4. 反向多比特 BFS：每个状态最多增长 3 个比特（TEXT / NAME / ESCAPE），严格 O(V + E_expanded)。
        let mut state_bits = vec![0u8; n_states];
        let mut in_queue = vec![false; n_states];
        let mut queue: VecDeque<usize> = VecDeque::new();
        for (n, node) in self.nodes.iter().enumerate() {
            let m_bit = if met[n] { TEXT } else { 0 };
            let n_bit = if named[n] { NAME } else { 0 };
            let max_down = if node.global { 1 } else { 2 };
            for part in 0..2usize {
                let local = (if part != 0 { node.sinks & !NAME } else { node.sinks }) | m_bit | (if part == 0 { n_bit } else { 0 });
                if local != 0 {
                    for down in 0..max_down {
                        let s = (n << 2) | (part << 1) | down;
                        state_bits[s] = local;
                        in_queue[s] = true;
                        queue.push_back(s);
                    }
                }
            }
        }
        let mut steps = 0usize;
        while let Some(v) = queue.pop_front() {
            steps = steps.wrapping_add(1);
            if steps.is_multiple_of(4096) {
                task.check()?;
            }
            in_queue[v] = false;
            let v_bits = state_bits[v];
            for &u_u32 in &rev_edges[rev_head[v]..rev_head[v + 1]] {
                let u = u_u32 as usize;
                let before = state_bits[u];
                let after = before | v_bits;
                if after != before {
                    state_bits[u] = after;
                    if !in_queue[u] {
                        in_queue[u] = true;
                        queue.push_back(u);
                    }
                }
            }
        }
        task.check()?;
        // 5. 每个常量只需按位或合并其起点与 `through` 返回点的比特。
        let class = |bits: u8| {
            if bits & NAME != 0 {
                Class::Keep
            } else if bits & TEXT != 0 {
                Class::Text
            } else if bits & ESCAPE != 0 {
                Class::Unknown
            } else {
                Class::Keep
            }
        };
        let mut classes: HashMap<(u32, usize, usize), u8> = HashMap::new();
        for l in literals {
            let mut bits = l.sinks;
            for &(n, part, down) in &l.starts {
                if let Some(s) = self.canon_state(n, part, down) {
                    bits |= state_bits[s];
                }
            }
            for &(site, m) in &l.calls {
                self.for_each_through(site, m, |x, cut| {
                    if let Some(s) = self.canon_state(x, cut, false) {
                        bits |= state_bits[s];
                    }
                });
            }
            if l.compared.iter().any(|&n| shown.get(n as usize).copied().unwrap_or(false)) {
                bits |= TEXT;
            }
            *classes.entry(l.place).or_default() |= bits;
        }
        self.classes = classes.into_iter().map(|(k, b)| (k, class(b))).filter(|(_, c)| *c != Class::Keep).collect();
        Ok(())
    }

    /// 脚本 `id` 第 `arg` 个参数里第 `m` 个字符串归哪类。
    pub fn class(&self, id: u32, arg: usize, m: usize) -> Class {
        self.classes.get(&(id, arg, m)).copied().unwrap_or(Class::Keep)
    }

    /// 调用这个标签会不会显示正文；不知道（没有这个子程序、里面有动态的调用）的是 None。
    pub fn speaks(&self, label: &str) -> Option<bool> {
        let f = *self.funcs.get(label)?;
        // 它自己，和它调用的。
        let mut seen = BTreeSet::from([f]);
        let mut todo = vec![f];
        while let Some(f) = todo.pop() {
            if f == u32::MAX {
                return None;
            }
            if self.speaks.contains(&f) {
                return Some(true);
            }
            todo.extend(self.callees.get(&f).into_iter().flatten().filter(|c| seen.insert(**c)));
        }
        Some(false)
    }

    pub fn site(&self, n: u32) -> Option<&Site> {
        self.sites.get(n as usize)
    }

    /// 标签 `label` 的第 `n` 个字符串形参，原样（前后只接常量、途中不改写）传给了 `stop` 认得的哪些调用。
    pub fn targets(&self, label: &str, n: u8, stop: &dyn Fn(&str, u8) -> bool) -> Vec<Target> {
        const MAX_VISITS: usize = 8192;
        let Some(&start) = self.funcs.get(label).and_then(|f| self.params.get(&(*f, n))) else { return Vec::new() };
        enum Frame {
            Enter(u32, String, String),
            Exit(u32),
        }
        let mut out: Vec<Target> = Vec::new();
        let mut out_seen: HashSet<Target> = HashSet::new();
        let mut seen: HashSet<(u32, String, String)> = HashSet::new();
        let mut active: HashMap<u32, usize> = HashMap::new();
        let mut todo = vec![Frame::Enter(start, String::new(), String::new())];
        let mut visits = 0usize;
        while let Some(frame) = todo.pop() {
            let (node, prefix, suffix) = match frame {
                Frame::Exit(node) => {
                    active.remove(&node);
                    continue;
                }
                Frame::Enter(node, prefix, suffix) => (node, prefix, suffix),
            };
            let Some(x) = self.nodes.get(node as usize) else { continue };
            let len = prefix.len() + suffix.len();
            if self.rewritten.contains(&node) || len > 256 {
                continue;
            }
            if active.get(&node).is_some_and(|&prev| len > prev) {
                continue;
            }
            if !seen.insert((node, prefix.clone(), suffix.clone())) {
                continue;
            }
            visits += 1;
            if visits > MAX_VISITS {
                break;
            }
            if let std::collections::hash_map::Entry::Vacant(e) = active.entry(node) {
                e.insert(len);
                todo.push(Frame::Exit(node));
            }
            for e in &x.edges {
                match &e.kind {
                    Kind::Whole(Some((a, b))) => {
                        let next_len = len + a.len() + b.len();
                        if next_len <= 256 && !active.get(&e.to).is_some_and(|&prev| next_len > prev) {
                            todo.push(Frame::Enter(e.to, format!("{a}{prefix}"), format!("{suffix}{b}")));
                        }
                    }
                    Kind::Down(site, m, Some((a, b))) => {
                        let next_len = len + a.len() + b.len();
                        if self.sites.get(*site as usize).is_some_and(|s| stop(&s.label, *m)) {
                            let t = Target { site: *site, param: *m, prefix: format!("{a}{prefix}"), suffix: format!("{suffix}{b}") };
                            if out_seen.insert(t.clone()) {
                                out.push(t);
                            }
                        } else if next_len <= 256 && !active.get(&e.to).is_some_and(|&prev| next_len > prev) {
                            todo.push(Frame::Enter(e.to, format!("{a}{prefix}"), format!("{suffix}{b}")));
                        }
                    }
                    _ => {}
                }
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::asm::tests::commands;

    const CP: Codepage = Codepage::Cp932;

    /// 框架那样的小工具：取一段、转小写；画字、放图、当名字用、存全局、动态调用。
    const LIB: &str = concat!(
        "LABEL lib.mid\n",
        "  1  STR SET:s=$3000, SET:s=\"\"\n",
        "  1  VARACT SET:s=$55(1), LET:s=$3000, COPY:i=1\n",
        "  1  RETURN RSTR:s=$3000\n",
        "LABEL lib.lower\n",
        "  2  STR SET:s=$3001, SET:s=\"\"\n",
        "  2  VARACT SET:s=$55(1), LET:s=$3001, LOWER:i=1\n",
        "  2  RETURN RSTR:s=$3001\n",
        "LABEL lib.draw\n",
        "  3  GOSUB #0:s=\"lib.mid\", PSTR:s=$55(1)\n",
        "  3  STR SET:s=$3002, SET:s=$62(1)\n",
        "  3  CGACT ID:s=\"T\", SETSTR:s=$3002\n",
        "  3  SOUND FILE:s=\"gaiji/\" + $3002\n",
        "  3  RETURN\n",
        "LABEL lib.load\n",
        "  4  GOSUB #0:s=\"lib.lower\", PSTR:s=$55(1)\n",
        "  4  LET s:$3003 = s:\"cg/\" + $62(1)\n",
        "  4  SOUND FILE:s=$3003\n",
        "  4  DIALOG STR:s=\"[\" + $3003 + \"]\"\n",
        "  4  RETURN\n",
        "LABEL lib.name\n",
        "  5  IF cond:i=$55(1) == $3004(@1), else=none, end=L1\nL1:\n  5  IFEND\n",
        "  5  DIALOG STR:s=$55(1)\n",
        "  5  RETURN\n",
        "LABEL lib.put\n",
        "  6  LET s:$3005(@1) = s:$55(1)\n",
        "  6  RETURN\n",
        "LABEL lib.show\n",
        "  7  DIALOG STR:s=$3005(3)\n",
        "  7  RETURN\n",
        "LABEL lib.mark\n",
        "  8  LET s:$3006 = s:$55(1)\n",
        "  8  RETURN\n",
        "LABEL lib.text\n",
        "  9  GOSUB #0:s=\"lib.mid\", PSTR:s=$122\n",
        "  9  LET s:$3007 = s:$62(1)\n",
        "  9  IF cond:i=$3007 == $3006 | $3007 == \"、\" | $3007 == \"\", else=none, end=L2\nL2:\n  9  IFEND\n",
        "  9  RETURN\n",
        "LABEL lib.a\n  10  GO #0:s=\"lib.shared\"\n",
        "LABEL lib.shared\n  10  DIALOG STR:s=$55(1)\n  10  RETURN\n",
        "LABEL lib.any\n  11  GOSUB #0:s=$55(1), PSTR:s=$55(2)\n  11  RETURN\n",
        "LABEL lib.plug\n  13  PLUG NAME:s=$55(1)\n  13  RETURN\n",
    );

    const ENTRY_LIB: &str = "LABEL lib.entry\n  12  DIALOG STR:s=$62(1)\n  12  RETURN\n";

    fn classify(src: &str) -> Vec<(String, Class)> {
        let c = commands();
        let a = asm::assemble(
            &format!(".version 555\n.encoding cp932\nLABEL MAIN\n{src}  99  END\n{LIB}{}", if src.contains("lib.entry") { ENTRY_LIB } else { "" }),
            &c,
        )
        .unwrap();
        let labels: Vec<Label> = a.labels.iter().map(|(n, i)| Label { name: n.clone(), instruction: *i, script: 1, if_depth: 0, loop_depth: 0 }).collect();
        let f = Flow::build(&[(1, &a.script)], &c, &labels, Version::of(555).unwrap(), CP).unwrap();
        let mut out = Vec::new();
        for (_, i, first, args) in a.script.each().take_while(|(_, i, ..)| c.name(i.op) != Some("END")) {
            for (k, _) in args.iter().enumerate().filter(|(k, x)| asm::has_data(c.name(i.op).unwrap(), *k, x)) {
                for (m, t) in expr::strings(a.script.value(&args[k]).unwrap()).into_iter().enumerate() {
                    out.push((encoding::decode(t, CP), f.class(1, first + k, m)));
                }
            }
        }
        out
    }

    fn class(src: &str, text: &str) -> Class {
        let list = classify(src);
        list.iter().find(|x| x.0 == text).unwrap_or_else(|| panic!("{list:?}")).1
    }

    #[test]
    fn strings_are_followed_to_their_use() {
        let call = |label: &str, text: &str| format!("  1  GOSUB #0:s=\"{label}\", PSTR:s=\"{text}\"\n");
        for (label, want) in [
            // 画出来的（取出来的一段又当文件名用，不算文件名）。
            ("lib.draw", Class::Text),
            // 文件名（也显示在出错信息里）；中间经过的小工具不和别的调用混。
            ("lib.load", Class::Keep),
            // 和别的字符串比较的是名字，显示了也不换。
            ("lib.name", Class::Keep),
            // 存进全局，别处显示。
            ("lib.put", Class::Text),
            // 和正文比较的跟着正文换。
            ("lib.mark", Class::Text),
            // 经过 GO 到了公用的一段。
            ("lib.a", Class::Text),
            // 没流到外面的。
            ("lib.mid", Class::Keep),
            // 看不懂的。
            ("lib.plug", Class::Unknown),
            ("nowhere", Class::Unknown),
        ] {
            assert_eq!(class(&call(label, "あ"), "あ"), want, "{label}");
            // 拼接的也一样；标签自己不换。
            let joined = format!("  1  GOSUB #0:s=\"{label}\", PSTR:s=\"x\" + \"あ\"\n");
            assert_eq!((class(&joined, "あ"), class(&joined, label)), (want, Class::Keep), "{label}");
        }
        // 返回值回到自己的调用处。
        let back = |label: &str, then: &str| format!("  1  GOSUB #0:s=\"{label}\", PSTR:s=\"あ\"\n  1  {then}\n");
        assert_eq!(class(&back("lib.lower", "DIALOG STR:s=$62(1)"), "あ"), Class::Text);
        assert_eq!(class(&back("lib.mid", "SOUND FILE:s=$62(1)"), "あ"), Class::Keep);
        assert_eq!(class(&back("lib.lower", "SOUND FILE:s=$62(1)"), "あ"), Class::Keep);
        let two = "  1  GOSUB #0:s=\"lib.lower\", PSTR:s=\"あ\"\n  1  GOSUB #0:s=\"lib.mid\", PSTR:s=\"い\"\n  1  DIALOG STR:s=$62(1)\n";
        assert_eq!((class(two, "あ"), class(two, "い")), (Class::Keep, Class::Text));
        // 子程序一进来就读的是进来之前那次的。
        assert_eq!(class(&back("lib.lower", "GOSUB #0:s=\"lib.entry\""), "あ"), Class::Text);
        // 动态的调用：标签不换，传过去的看不懂。
        let any = "  1  GOSUB #0:s=\"lib.any\", PSTR:s=\"あ\", PSTR2:s=\"い\"\n";
        assert_eq!((class(any, "あ"), class(any, "い")), (Class::Keep, Class::Unknown));
        // 流程里的比较、命令自己的形参、赋值。
        assert_eq!(class("  1  DIALOG STR:s=\"あ\"\n", "あ"), Class::Text);
        assert_eq!(class("  1  LET s:$4000 = s:\"あ\"\n  1  DIALOG STR:s=$4000\n", "あ"), Class::Text);
        assert_eq!(class("  1  LET s:$4000(2) = s:\"あ\"\n  1  DIALOG STR:s=$4000(1)\n", "あ"), Class::Keep);
        assert_eq!(class("  1  IF cond:i=$122 == \"あ\", else=none, end=L9\nL9:\n  1  IFEND\n", "あ"), Class::Text);
        assert_eq!(class("  1  IF cond:i=$4001 == \"あ\", else=none, end=L9\nL9:\n  1  IFEND\n", "あ"), Class::Keep);
        // 引擎也执行不了的式子。
        assert_eq!(class("  1  LET s:$4000 = s:rpn[\"あ\" \"い\"]\n", "い"), Class::Unknown);
    }

    #[test]
    fn parameters_are_traced_unchanged() {
        let c = commands();
        let src = concat!(
            ".version 555\n.encoding cp932\n",
            "LABEL API\n  1  RETURN\n",
            "LABEL A\n  1  STR SET:s=$10, SET:s=$55(1)\n  1  GOSUB #0:s=\"API\", PINT:i=5, PSTR2:s=\"../\" + $10 + \"_x\"\n  1  RETURN\n",
            // 改写过的、拼了变量的不算。
            "LABEL B\n  2  STR SET:s=$11, SET:s=$55(1)\n  2  LET s:$11 = s:\"\"\n  2  GOSUB #0:s=\"API\", PSTR2:s=$11\n  2  RETURN\n",
            "LABEL C\n  3  GOSUB #0:s=\"API\", PSTR2:s=$55(1) + $55(2)\n  3  RETURN\n",
            "LABEL D\n  4  GOSUB #0:s=\"A\", PSTR:s=$55(3)\n  4  RETURN\n",
            "LABEL E\n  5  WORD| x\n  5  RETURN\n",
            "LABEL F\n  6  GOSUB #0:s=\"E\"\n  6  RETURN\n",
            "LABEL G\n  7  GOSUB #0:s=$12\n  7  RETURN\n",
        );
        let a = asm::assemble(src, &c).unwrap();
        let labels: Vec<Label> = a.labels.iter().map(|(n, i)| Label { name: n.clone(), instruction: *i, script: 1, if_depth: 0, loop_depth: 0 }).collect();
        let f = Flow::build(&[(1, &a.script)], &c, &labels, Version::of(555).unwrap(), CP).unwrap();
        let targets = |l: &str, n: u8| -> Vec<(String, String, Option<i64>)> {
            let list = f.targets(l, n, &|l, n| (l, n) == ("API", 2));
            list.into_iter().map(|t| (t.prefix, t.suffix, f.site(t.site).unwrap().ints.get(&1).copied())).collect()
        };
        assert_eq!(targets("A", 1), [("../".into(), "_x".into(), Some(5))]);
        assert_eq!(targets("D", 3), targets("A", 1));
        assert!(targets("B", 1).is_empty() && targets("C", 1).is_empty() && targets("NOPE", 1).is_empty());
        assert_eq!((f.speaks("E"), f.speaks("F"), f.speaks("A"), f.speaks("G"), f.speaks("NOPE")), (Some(true), Some(true), Some(false), None, None));
        // 磁盘缓存序列化往返：targets / speaks / site / class 查询结果一致。
        let rt = Flow::from_cache_bytes(&f.to_cache_bytes()).unwrap();
        let rt_targets = |l: &str, n: u8| -> Vec<(String, String, Option<i64>)> {
            let list = rt.targets(l, n, &|l, n| (l, n) == ("API", 2));
            list.into_iter().map(|t| (t.prefix, t.suffix, rt.site(t.site).unwrap().ints.get(&1).copied())).collect()
        };
        assert_eq!(rt_targets("A", 1), targets("A", 1));
        assert_eq!(rt_targets("D", 3), targets("D", 3));
        assert!(rt_targets("B", 1).is_empty() && rt_targets("C", 1).is_empty());
        assert_eq!((rt.speaks("E"), rt.speaks("F"), rt.speaks("A"), rt.speaks("G"), rt.speaks("NOPE")), (Some(true), Some(true), Some(false), None, None));
        // 参数数据越界：报错。
        let mut bad = a.script.clone();
        bad.args[0].off = 1 << 20;
        assert!(Flow::build(&[(1, &bad)], &c, &labels, Version::of(555).unwrap(), CP).is_err());
    }

    /// Y1 回归：反向多比特 BFS 与参考正向可达实现在全局/截断/跨过程返回/比较/多起点组合下结果完全一致。
    #[test]
    fn classify_reverse_bfs_matches_complex_flows() {
        let src = concat!(
            // 嵌套子程序链：lib.chain -> lib.mid (Part) -> 返回后再进 lib.draw / lib.load / lib.name
            "  1  GOSUB #0:s=\"lib.lower\", PSTR:s=\"txt_ret\"\n",
            "  1  GOSUB #0:s=\"lib.a\", PSTR:s=$62(1)\n",
            // 先经过 lib.mid（Part）再传给文件名命令：取出来的一段当文件名不算 Keep，但若同时流到 DIALOG 则算 Text。
            "  2  GOSUB #0:s=\"lib.mid\", PSTR:s=\"part_both\"\n",
            "  2  SOUND FILE:s=$62(1)\n",
            "  2  DIALOG STR:s=$62(1)\n",
            // 经过 IF 分支合流（覆盖基本块数据流合并）：跳过分支保留 branch_a，进入分支覆盖为 branch_b，合流后共同读 $62(1)。
            "  3  GOSUB #0:s=\"lib.lower\", PSTR:s=\"branch_a\"\n",
            "  3  IF cond:i=@1 == 1, else=none, end=L10\n",
            "  3  GOSUB #0:s=\"lib.mid\", PSTR:s=\"branch_b\"\n",
            "L10:\n",
            "  3  IFEND\n",
            "  3  DIALOG STR:s=$62(1)\n",
            // 同一常量进入一个与非正文比较的变量且同时显示：NAME 优先于 TEXT，保持 Keep。
            "  4  LET s:$4100 = s:\"named_id\"\n",
            "  4  IF cond:i=$4100 == \"fixed_key\", else=none, end=L11\n",
            "L11:\n",
            "  4  IFEND\n",
            "  4  DIALOG STR:s=$4100\n",
            // 同一个字符串常量通过全局变量再进入子程序返回后显示。
            "  5  GOSUB #0:s=\"lib.put\", PSTR:s=\"via_global\"\n",
            // 既流到未知命令又流到正文：TEXT 优先于 ESCAPE。
            "  6  LET s:$4101 = s:\"text_and_esc\"\n",
            "  6  PLUG NAME:s=$4101\n",
            "  6  DIALOG STR:s=$4101\n",
            // 仅流到未知命令：Unknown。
            "  7  LET s:$4102 = s:\"only_esc\"\n",
            "  7  PLUG NAME:s=$4102\n",
        );
        assert_eq!(class(src, "txt_ret"), Class::Text);
        assert_eq!(class(src, "part_both"), Class::Text);
        assert_eq!(class(src, "branch_a"), Class::Text);
        assert_eq!(class(src, "branch_b"), Class::Text);
        assert_eq!(class(src, "named_id"), Class::Keep);
        assert_eq!(class(src, "via_global"), Class::Text);
        assert_eq!(class(src, "text_and_esc"), Class::Text);
        assert_eq!(class(src, "only_esc"), Class::Unknown);
    }

    /// Y2 回归：双分支追加前后缀的环路调用必须在 `Flow::targets` 中瞬间终止，不出现 O(2^256) 指数爆炸。
    #[test]
    fn targets_terminates_immediately_on_branching_affix_cycle() {
        let c = commands();
        let src = concat!(
            ".version 555\n.encoding cp932\n",
            "LABEL API\n  1  RETURN\n",
            "LABEL CYC\n",
            "  2  GOSUB #0:s=\"API\", PSTR2:s=$55(1)\n",
            "  2  GOSUB #0:s=\"CYC\", PSTR:s=\"a\" + $55(1)\n",
            "  2  GOSUB #0:s=\"CYC\", PSTR:s=\"b\" + $55(1)\n",
            "  2  RETURN\n",
            "LABEL PING\n",
            "  3  GOSUB #0:s=\"PONG\", PSTR:s=\"p\" + $55(1)\n",
            "  3  GOSUB #0:s=\"PONG\", PSTR:s=\"q\" + $55(1)\n",
            "  3  RETURN\n",
            "LABEL PONG\n",
            "  4  GOSUB #0:s=\"API\", PSTR2:s=$55(1) + \"_end\"\n",
            "  4  GOSUB #0:s=\"PING\", PSTR:s=$55(1) + \"r\"\n",
            "  4  GOSUB #0:s=\"PING\", PSTR:s=$55(1) + \"s\"\n",
            "  4  RETURN\n",
        );
        let a = asm::assemble(src, &c).unwrap();
        let labels: Vec<Label> = a.labels.iter().map(|(n, i)| Label { name: n.clone(), instruction: *i, script: 1, if_depth: 0, loop_depth: 0 }).collect();
        let f = Flow::build(&[(1, &a.script)], &c, &labels, Version::of(555).unwrap(), CP).unwrap();
        let cyc = f.targets("CYC", 1, &|l, n| (l, n) == ("API", 2));
        assert_eq!(cyc.len(), 1);
        assert_eq!((cyc[0].prefix.as_str(), cyc[0].suffix.as_str()), ("", ""));
        let ping = f.targets("PING", 1, &|l, n| (l, n) == ("API", 2));
        assert_eq!(ping.len(), 2);
        let affixes: BTreeSet<(&str, &str)> = ping.iter().map(|t| (t.prefix.as_str(), t.suffix.as_str())).collect();
        assert_eq!(affixes, BTreeSet::from([("p", "_end"), ("q", "_end")]));
    }
}
