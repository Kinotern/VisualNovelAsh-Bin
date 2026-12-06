//! 脚本（IR）→ 移植包的场景事件。
//!
//! - 参数按引擎的读法求值（逆向笔记 §2.3，old 0x42F830）：字符串参数 `"…"` 去引号、`@名` `_名` 是字符串变量、`:NamePrefix` / `:NameSuffix`
//!   是玩家的姓 / 名、别的 `:名` 报错得 NULL、其余原样（所以 `41("end",0)` 的文件是 `"0"`、`42("SE",00Sound.dat)` 的文件是 `00Sound.dat`）；
//!   整数参数 `TRUE` / `FALSE`、变量，其余 `atoi`（`\` 是 0）。
//! - 字符串变量的值：同一段直线代码里（中间没有标签、块、跳转、调用、线程）前面 `52` 赋的字面值；不然是全游戏只被 `52` 赋成同一个
//!   字面值的变量（`@DrawCall` 之类）。别的写字符串的命令（54、57、59、93、153、160、172）写的算“值不定”；目标名本身是变量的写入
//!   见 [`Globals::finish`]。
//! - 块（`120` if、`121` else、`122` else if、`123` loop、`124` break、`125` continue）写成 `if` / `goto` / `label`：
//!   引擎跳过一个块时逐字节数花括号（不看引号，跳过双字节字），找到配对的 `}` 再跳到它后面的 `;`（逆向笔记 §3.3、§1.4 D6）。
//!   这里按语句配对，并核对块里别的语句（正文、字符串、注释）的字节里没有花括号、`}` 语句以 `;` 结尾——这样两种配法一样。
//!   条件只认“变量 比较 常数”（`_a,1,=,`、`_a,`（非 0）、`1,_a,<,`……）和常数；else / else if 要紧跟在前一块的 `}` 后面。
//!   认不了的块原样写 `native`（不带 core），块里面的语句照常转换。转换了的块头、花括号写 `native` 并带 `core = true`。
//!   补出来的标签叫 `@b<指令序号>-next` / `-end` / `-top`，和脚本里的标签重名时报错。

use std::collections::{BTreeMap, BTreeSet, HashMap};

use anyhow::{Result, bail};
use vnab_core::ir::{self as ir, ArgName, ControlFlowOperation, Operation, StorageOperation, Value};
use vnab_core::port::{Line, Scene, Unresolved};

use crate::port_text::{Converted, Markup, var_id};
use crate::script::HEADER;
use crate::text::Codepage;

/// 一个场景要用的别的场景的信息：场景名和标签表里的名字（引擎跳转时按标签表找，区分大小写，old 0x432680 的 `strcmp`）。
pub(crate) struct Target {
    pub scene: String,
    pub labels: Vec<Vec<u8>>,
}

/// 标签表（100 行 × (名字[32] + 位置)）里的名字。
pub(crate) fn table_labels(table: &[u8]) -> Vec<Vec<u8>> {
    table
        .chunks(36)
        .filter_map(|row| row.get(..32))
        .map(|n| n[..n.iter().position(|&b| b == 0).unwrap_or(n.len())].to_vec())
        .filter(|n| !n.is_empty())
        .collect()
}

/// 字符串参数（引擎的字符串求值，逆向笔记 §2.3）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Str {
    Lit(Vec<u8>),
    /// 字符串变量（名字小写）。
    Var(String),
    /// 玩家的姓（0）/ 名（1）。
    Player(u8),
    Null,
}

pub(crate) fn str_arg(raw: &[u8], lead: &dyn Fn(u8) -> bool) -> Str {
    if raw == b"NULL" {
        return Str::Null;
    }
    match raw.first() {
        Some(&b) if lead(b) => Str::Lit(raw.to_vec()),
        Some(b'"') => Str::Lit(raw[1..raw.len() - usize::from(raw.len() > 1 && raw.ends_with(b"\""))].to_vec()),
        Some(b'@' | b'_') => Str::Var(String::from_utf8_lossy(raw).to_lowercase()),
        Some(b':') if raw.eq_ignore_ascii_case(b":NamePrefix") => Str::Player(0),
        Some(b':') if raw.eq_ignore_ascii_case(b":NameSuffix") => Str::Player(1),
        // 别的 `:名`：引擎报错，结果是 NULL（old 0x42F830）。
        Some(b':') => Str::Null,
        _ => Str::Lit(raw.to_vec()),
    }
}

/// 整数参数：常数或变量（id 见 [`var_id`]）；变量的写法不对是 `None`。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Int {
    Lit(i64),
    Var(String),
}

pub(crate) fn int_arg(raw: &[u8]) -> Option<Int> {
    match raw {
        b"TRUE" => return Some(Int::Lit(1)),
        b"FALSE" => return Some(Int::Lit(0)),
        [b':' | b'@' | b'_', ..] => return var_id(&String::from_utf8_lossy(raw)).map(Int::Var),
        _ => {}
    }
    // atoi：前导空白、正负号、十进制数字，其余停下（没有数字是 0）。
    let s = raw.iter().skip_while(|b| b.is_ascii_whitespace()).copied().collect::<Vec<_>>();
    let (neg, digits) = match s.first() {
        Some(b'-') => (true, &s[1..]),
        Some(b'+') => (false, &s[1..]),
        _ => (false, &s[..]),
    };
    let mut v: i64 = 0;
    for d in digits.iter().take_while(|b| b.is_ascii_digit()) {
        v = (v * 10 + i64::from(d - b'0')).min(i64::from(u32::MAX));
    }
    Some(Int::Lit(i64::from(if neg { (-v) as i32 } else { v as i32 })))
}

/// 写字符串变量的命令：第一个参数是变量名（字符串）。
const STRING_WRITERS: [u32; 9] = [50, 52, 54, 57, 59, 93, 153, 160, 172];

/// 全游戏的字符串常数：只被 `52` 赋成同一个字面值的变量（见模块说明）。先 [`Globals::add`] 全部脚本，再 [`Globals::finish`]。
#[derive(Default)]
pub(crate) struct Globals {
    /// 写入：(目标变量名的参数, 字面值)。
    writes: Vec<(Str, Option<Vec<u8>>)>,
    /// 声明成字符串的变量（`50(名字,1)`，小写）。
    strings: std::collections::HashSet<String>,
    values: HashMap<String, Option<Vec<u8>>>,
    /// 有目标定不了的写入：哪个变量都可能被改。
    poisoned: bool,
}

impl Globals {
    pub fn add(&mut self, s: &ir::Script, body: &[u8], lead: &dyn Fn(u8) -> bool) {
        for ins in &s.instructions {
            if ins.opcode.namespace != "eagls.command" || !STRING_WRITERS.contains(&ins.opcode.code) {
                continue;
            }
            let Some(dest) = ins.args.first().map(|a| str_arg(raw(body, &a.span), lead)) else { continue };
            // 声明（50）不赋值；类型 1 是字符串（逆向笔记 §3.4）。
            if ins.opcode.code == 50 {
                if let Str::Lit(name) = &dest
                    && ins.args.get(1).and_then(|a| int_arg(raw(body, &a.span))) == Some(Int::Lit(1))
                {
                    self.strings.insert(String::from_utf8_lossy(name).to_lowercase());
                }
                continue;
            }
            let value = match (ins.opcode.code, ins.args.get(1).map(|a| str_arg(raw(body, &a.span), lead))) {
                (52, Some(Str::Lit(v))) if ins.args.len() == 2 => Some(v),
                _ => None,
            };
            self.writes.push((dest, value));
        }
    }

    /// 算出常数。目标名是字面值的直接记；是变量的，目标是那个变量的值（引擎先按字符串求值，old 0x42F830）：
    /// 它不是声明过的字符串变量（带下标的、整型的、`:` 开头的别的名字）时求值是 NULL、什么也不写；值是常数时只影响那一个变量；
    /// 别的情况哪个变量都可能被写。
    pub fn finish(&mut self) {
        let writes = std::mem::take(&mut self.writes);
        let put = |values: &mut HashMap<String, Option<Vec<u8>>>, key: String, value: Option<Vec<u8>>| match values.get(&key) {
            Some(old) if *old != value => {
                values.insert(key, None);
            }
            Some(_) => {}
            None => {
                values.insert(key, value);
            }
        };
        for (dest, value) in &writes {
            if let Str::Lit(name) = dest {
                put(&mut self.values, String::from_utf8_lossy(name).to_lowercase(), value.clone());
            }
        }
        for (dest, _) in &writes {
            match dest {
                Str::Lit(_) | Str::Null => {}
                Str::Var(n) if !self.strings.contains(n) => {}
                Str::Var(n) => match self.values.get(n).cloned().flatten() {
                    Some(target) => put(&mut self.values, String::from_utf8_lossy(&target).to_lowercase(), None),
                    None => self.poisoned = true,
                },
                Str::Player(_) => self.poisoned = true,
            }
        }
    }

    fn get(&self, name: &str) -> Option<&[u8]> {
        if self.poisoned {
            return None;
        }
        self.values.get(name)?.as_deref()
    }

    /// 玩家的姓、名：脚本里只被赋成一个字面值的（游戏开始时的默认名），不然是空的。
    pub fn player(&self, k: u8) -> Option<&[u8]> {
        self.get(if k == 0 { ":nameprefix" } else { ":namesuffix" })
    }
}

/// 参数的原字节（IR 的区间是解密后文件里的位置，正文在标签表之后）。
pub(crate) fn raw<'a>(body: &'a [u8], span: &ir::Span) -> &'a [u8] {
    let from = (span.offset as usize).saturating_sub(HEADER);
    body.get(from..from + span.size as usize).unwrap_or_default()
}

/// 条件：常数，或“变量 比较 常数”。
#[derive(Debug, Clone, PartialEq, Eq)]
enum Cond {
    Const(bool),
    Cmp(String, &'static str, i64),
}

impl Cond {
    fn not(&self) -> Cond {
        match self {
            Cond::Const(b) => Cond::Const(!b),
            Cond::Cmp(v, c, n) => Cond::Cmp(
                v.clone(),
                match *c {
                    "==" => "!=",
                    "!=" => "==",
                    ">" => "<=",
                    "<" => ">=",
                    "<=" => ">",
                    _ => "<",
                },
                *n,
            ),
        }
    }
}

/// 逆波兰式的一项。
enum Term {
    Num(i64),
    Var(String),
    Op(char),
}

/// 一项：IR 的 token 加上原字节（引擎只看第一个字节判断是不是运算符：`-` 后面还有字的是数，逆向笔记 §4）。
fn term(t: &ir::Token) -> Option<Term> {
    let first = *t.raw.first()?;
    let op = b"!%&*+-/<=>^|".contains(&first) && !(first == b'-' && t.raw.len() > 1);
    if op {
        return (t.raw.len() == 1).then_some(Term::Op(first as char));
    }
    match t.opcode.operation {
        Operation::Storage(StorageOperation::Push) => match t.args.first().map(|a| &a.value) {
            Some(Value::Integer(n)) => Some(Term::Num(*n)),
            _ => None,
        },
        Operation::Storage(StorageOperation::Load) => match int_arg(&t.raw)? {
            Int::Lit(n) => Some(Term::Num(n)),
            Int::Var(v) => Some(Term::Var(v)),
        },
        _ => None,
    }
}

fn terms(v: &Value) -> Option<Vec<Term>> {
    match v {
        Value::Expression(tokens) => tokens.iter().map(term).collect(),
        _ => None,
    }
}

/// 条件（逆向笔记 §4：结果是栈底那一项，非 0 为真；`=` `!` `>` `<` 是比较）。
fn cond(v: &Value) -> Option<Cond> {
    let t = terms(v)?;
    let cmp = |c: char, swap: bool| -> Option<&'static str> {
        Some(match (c, swap) {
            ('=', _) => "==",
            ('!', _) => "!=",
            ('>', false) | ('<', true) => ">",
            ('<', false) | ('>', true) => "<",
            _ => return None,
        })
    };
    match t.as_slice() {
        [Term::Num(n)] => Some(Cond::Const(*n != 0)),
        [Term::Var(v)] => Some(Cond::Cmp(v.clone(), "!=", 0)),
        [Term::Var(v), Term::Num(n), Term::Op(c)] => Some(Cond::Cmp(v.clone(), cmp(*c, false)?, *n)),
        [Term::Num(n), Term::Var(v), Term::Op(c)] => Some(Cond::Cmp(v.clone(), cmp(*c, true)?, *n)),
        _ => None,
    }
}

/// 赋值语句 `变量=式` → (变量, 运算符, 常数)。
fn assignment(ins: &ir::Instruction) -> Option<(String, &'static str, i64)> {
    let dest = match terms(&ins.args.first()?.value)?.as_slice() {
        [Term::Var(v)] => v.clone(),
        _ => return None,
    };
    match terms(&ins.args.get(1)?.value)?.as_slice() {
        [Term::Num(n)] => Some((dest, "=", *n)),
        [Term::Var(x), Term::Num(n), Term::Op(c)] if *x == dest => {
            let op = match c {
                '+' => "+=",
                '-' => "-=",
                '*' => "*=",
                '/' => "/=",
                '%' => "%=",
                '^' => "&=",
                _ => return None,
            };
            Some((dest, op, *n))
        }
        _ => None,
    }
}

/// 转换时收集的东西（整个游戏）。
#[derive(Default)]
pub(crate) struct Collected {
    pub lines: Vec<Line>,
    pub strings: vnab_core::port::Strings,
    /// 用到的声音：名字 → 种类（bgm / se / voice）。同一个声音几种用法时 kind 写 unknown。
    pub sound_kinds: BTreeMap<String, &'static str>,
    /// 变量 id → 第一次见到的写法。
    pub vars: BTreeMap<String, String>,
    /// 说话人：原名 → 名字的写法。
    pub speakers: BTreeMap<String, String>,
    pub unresolved: Vec<Unresolved>,
    /// 命令号 → 用了几次（ext/eagls/commands.toml）。
    pub commands: BTreeMap<u32, usize>,
    /// 文字转换失败（正文的写法认不出）：(台词 id, 错误)。
    pub text_errors: Vec<(String, String)>,
}

impl Collected {
    pub fn var(&mut self, id: &str, spelling: &str) {
        self.vars.entry(id.to_owned()).or_insert_with(|| spelling.to_owned());
    }

    fn texts(&mut self, c: &Converted) {
        for v in &c.vars {
            self.var(v, v);
        }
    }
}

/// 一个场景转换要用的东西。
pub(crate) struct Ctx<'a> {
    pub scene: &'a str,
    /// 脚本的成员名（`41("x","0")` 跳本脚本）。
    pub member: &'a str,
    pub origin: &'a str,
    pub body: &'a [u8],
    pub ir: &'a ir::Script,
    pub cp: Codepage,
    pub markup: &'a Markup<'a>,
    pub comma: bool,
    /// 脚本成员名（小写）→ 场景。
    pub targets: &'a HashMap<String, Target>,
    pub globals: &'a Globals,
    /// 声音：名字（小写去扩展名）→ 资源 id；影片：文件名（小写）→ 资源 id。
    pub sounds: &'a HashMap<String, String>,
    pub movies: &'a HashMap<String, String>,
}

/// 命令 100 的通道 → 声音的种类：引擎按通道取音量，0–1 是 BGM、2–5 是效果音、6 是语音（逆向笔记 §3.7）。
fn channel_kind(ch: i64) -> Option<&'static str> {
    match ch {
        0 | 1 => Some("bgm"),
        2..=5 => Some("se"),
        6 => Some("voice"),
        _ => None,
    }
}

fn table<const N: usize>(op: &str, fields: [(&str, toml::Value); N]) -> toml::Table {
    let mut t = toml::Table::new();
    t.insert("op".into(), op.into());
    for (k, v) in fields {
        t.insert(k.into(), v);
    }
    t
}

fn cond_table(var: &str, cmp: &str, value: i64) -> toml::Value {
    let mut t = toml::Table::new();
    t.insert("var".into(), var.into());
    t.insert("cmp".into(), cmp.into());
    t.insert("value".into(), value.into());
    toml::Value::Table(t)
}

/// 块的转换计划：每条指令前后补的事件、自己的 native 是否带 core。
#[derive(Default)]
struct Plan {
    pre: HashMap<usize, Vec<toml::Table>>,
    post: HashMap<usize, Vec<toml::Table>>,
    core: Vec<bool>,
    /// 已经算进块的指令（else / else if 头、break / continue）。
    done: Vec<bool>,
}

impl Ctx<'_> {
    fn raw(&self, span: &ir::Span) -> &[u8] {
        raw(self.body, span)
    }

    fn arg_raw(&self, ins: &ir::Instruction, k: usize) -> Option<&[u8]> {
        ins.args.get(k).map(|a| self.raw(&a.span))
    }

    fn label(&self, id: u64, what: &str) -> String {
        format!("@b{id}-{what}")
    }

    fn target(&self, label: &str) -> String {
        format!("{}:{label}", self.scene)
    }

    /// 一条语句（`{` `}` 以外）的字节里有没有引擎跳块时会数到的花括号（双字节字跳过）。
    fn has_brace(&self, ins: &ir::Instruction) -> bool {
        let b = self.raw(&ins.span);
        let mut i = 0;
        while i < b.len() {
            if (self.markup.lead)(b[i]) {
                i += 2;
                continue;
            }
            if matches!(b[i], b'{' | b'}') {
                return true;
            }
            i += 1;
        }
        false
    }

    fn is_syntax(ins: &ir::Instruction, c: u8) -> bool {
        ins.opcode.namespace == "eagls.syntax" && ins.opcode.code == u32::from(c)
    }

    fn is_command(ins: &ir::Instruction, codes: &[u32]) -> bool {
        ins.opcode.namespace == "eagls.command" && codes.contains(&ins.opcode.code)
    }

    /// 注释（不出事件、字节里没有花括号）。
    fn trivia(&self, ins: &ir::Instruction) -> bool {
        (Self::is_syntax(ins, b'/') || Self::is_syntax(ins, b';')) && !self.has_brace(ins)
    }

    /// 从 `from` 起跳过注释的下一条指令。
    fn next(&self, from: usize) -> Option<usize> {
        let list = &self.ir.instructions;
        (from..list.len()).find(|&k| !self.trivia(&list[k]))
    }

    /// 块头 `h` 的块：(`{` 的位置, `}` 的位置)。`{` 要紧跟着，块里别的语句没有花括号，`}` 以 `;` 结尾。
    fn block(&self, h: usize, close_of: &HashMap<usize, usize>, brace_prefix: &[usize]) -> Option<(usize, usize)> {
        let list = &self.ir.instructions;
        let o = self.next(h + 1)?;
        let c = *close_of.get(&o)?;
        let clean = brace_prefix[c] == brace_prefix[o + 1];
        (clean && self.raw(&list[c].span).ends_with(b";")).then_some((o, c))
    }

    fn header_cond(&self, h: usize) -> Option<Cond> {
        let ins = &self.ir.instructions[h];
        cond(&ins.args.iter().find(|a| a.name == ArgName::Condition)?.value)
    }

    fn plan(&self) -> Plan {
        let list = &self.ir.instructions;
        let n = list.len();
        let mut p = Plan { core: vec![false; n], done: vec![false; n], ..Default::default() };
        // 预计算前缀和：非 `{` / `}` 语句里含花括号的累计个数，供 `block()` 以 O(1) 判定区间是否干净。
        let mut brace_prefix = Vec::with_capacity(n + 1);
        brace_prefix.push(0usize);
        let mut dirty_count = 0usize;
        // 花括号按语句配对。
        let mut close_of: HashMap<usize, usize> = HashMap::new();
        let mut stack = Vec::new();
        for (k, ins) in list.iter().enumerate() {
            if Self::is_syntax(ins, b'{') {
                stack.push(k);
            } else if Self::is_syntax(ins, b'}') {
                if let Some(o) = stack.pop() {
                    close_of.insert(o, k);
                }
            } else if self.has_brace(ins) {
                dirty_count += 1;
            }
            brace_prefix.push(dirty_count);
        }
        let header =
            |k: usize| Self::is_command(&list[k], &[120, 121, 122, 123]) && list[k].opcode.operation == Operation::ControlFlow(ControlFlowOperation::Branch);
        let goto = |label: String| table("goto", [("target", self.target(&label).into())]);
        let label = |name: String| table("label", [("name", name.into())]);
        let if_not = |c: &Cond, label: String| -> Option<toml::Table> {
            match c.not() {
                Cond::Const(true) => Some(goto(label)),
                Cond::Const(false) => None,
                Cond::Cmp(v, cmp, value) => Some(table("if", [("cond", cond_table(&v, cmp, value)), ("goto", self.target(&label).into())])),
            }
        };
        // 循环：`{` 的位置 → (头, 顶上的标签, 结尾的标签)。
        let mut loops: HashMap<usize, (usize, Option<(String, String)>)> = HashMap::new();
        let mut headed: Vec<bool> = vec![false; n];
        for h in 0..n {
            if !header(h) {
                continue;
            }
            // 块头后面的 `{` 不是单独的块；循环（转不转换）都记下，break / continue 找最近的循环。
            if let Some(o) = self.next(h + 1).filter(|&o| Self::is_syntax(&list[o], b'{')) {
                headed[o] = true;
                if list[h].opcode.code == 123 {
                    loops.insert(o, (h, None));
                }
            }
            if p.done[h] {
                continue;
            }
            let Some((o, c)) = self.block(h, &close_of, &brace_prefix) else { continue };
            match list[h].opcode.code {
                120 => {
                    // if 链：后面紧跟的 else if / else。
                    let mut members = vec![(h, o, c)];
                    let mut ok = self.header_cond(h).is_some();
                    let mut at = c;
                    while let Some(k) = self.next(at + 1).filter(|&k| header(k) && matches!(list[k].opcode.code, 121 | 122)) {
                        let Some((o2, c2)) = self.block(k, &close_of, &brace_prefix) else {
                            ok = false;
                            break;
                        };
                        ok &= list[k].opcode.code == 121 || self.header_cond(k).is_some();
                        members.push((k, o2, c2));
                        at = c2;
                        if list[k].opcode.code == 121 {
                            break;
                        }
                    }
                    for (m, _, _) in &members {
                        p.done[*m] = true;
                    }
                    if !ok {
                        continue;
                    }
                    let end = self.label(list[h].id, "end");
                    let last = members.len() - 1;
                    for (i, (m, o2, c2)) in members.iter().enumerate() {
                        let next = if i == last { end.clone() } else { self.label(list[*m].id, "next") };
                        p.core[*m] = true;
                        p.core[*o2] = true;
                        p.core[*c2] = true;
                        if let Some(c) = self.header_cond(*m)
                            && let Some(e) = if_not(&c, next.clone())
                        {
                            p.post.entry(*m).or_default().push(e);
                        }
                        let post = p.post.entry(*c2).or_default();
                        if i != last {
                            post.push(goto(end.clone()));
                        }
                        post.push(label(next));
                    }
                }
                123 => {
                    p.done[h] = true;
                    let Some(c_) = self.header_cond(h) else { continue };
                    let (top, end) = (self.label(list[h].id, "top"), self.label(list[h].id, "end"));
                    p.pre.entry(h).or_default().push(label(top.clone()));
                    // 条件成立时退出（跳过整个块）。
                    match c_ {
                        Cond::Const(true) => p.post.entry(h).or_default().push(goto(end.clone())),
                        Cond::Const(false) => {}
                        Cond::Cmp(v, cmp, value) => {
                            p.post.entry(h).or_default().push(table("if", [("cond", cond_table(&v, cmp, value)), ("goto", self.target(&end).into())]))
                        }
                    }
                    p.core[h] = true;
                    p.core[o] = true;
                    p.core[c] = true;
                    let post = p.post.entry(c).or_default();
                    post.push(goto(top.clone()));
                    post.push(label(end.clone()));
                    loops.insert(o, (h, Some((top, end))));
                }
                _ => {}
            }
        }
        // break / continue：最近的那个循环（引擎从当前层往外找有循环起点的层）。没头的块（单独的 `{` … `}`）没有作用，带 core。
        let mut open: Vec<usize> = Vec::new();
        for (k, ins) in list.iter().enumerate() {
            if Self::is_syntax(ins, b'{') {
                open.push(k);
                if !headed[k]
                    && let Some(c) = close_of.get(&k)
                {
                    p.core[k] = true;
                    p.core[*c] = true;
                }
            } else if Self::is_syntax(ins, b'}') {
                open.pop();
            } else if Self::is_command(ins, &[124, 125]) {
                let found = open.iter().rev().find_map(|o| loops.get(o));
                if let Some((_, Some((top, end)))) = found {
                    p.core[k] = true;
                    p.post.entry(k).or_default().push(goto(if ins.opcode.code == 124 { end.clone() } else { top.clone() }));
                }
            }
        }
        p
    }

    /// 字符串参数的值：字面值；变量取同一段直线代码里前面的赋值或全游戏常数。
    fn string(&self, ins: &ir::Instruction, k: usize, local: &HashMap<String, Vec<u8>>) -> Option<Vec<u8>> {
        match str_arg(self.arg_raw(ins, k)?, self.markup.lead) {
            Str::Lit(v) => Some(v),
            Str::Var(name) => local.get(&name).cloned().or_else(|| self.globals.get(&name).map(<[u8]>::to_vec)),
            Str::Player(_) | Str::Null => None,
        }
    }

    fn int(&self, ins: &ir::Instruction, k: usize) -> Option<Int> {
        int_arg(self.arg_raw(ins, k)?)
    }

    fn lit_int(&self, ins: &ir::Instruction, k: usize) -> Option<i64> {
        match self.int(ins, k)? {
            Int::Lit(n) => Some(n),
            Int::Var(_) => None,
        }
    }

    fn decode(&self, b: &[u8]) -> String {
        crate::text::decode(b, self.cp)
    }

    /// 跳转目标 `场景:标签`：文件是 `"0"` 时是本场景。找不到场景、标签表里没有这个标签（引擎会报错、不跳）时记进 unresolved。
    fn jump(&self, ins: &ir::Instruction, local: &HashMap<String, Vec<u8>>, c: &mut Collected, place: &str) -> Option<String> {
        if ins.args.len() != 2 {
            return None;
        }
        let label = self.string(ins, 0, local)?;
        let file = self.string(ins, 1, local)?;
        let t = if file == b"0" { self.targets.get(&self.member.to_lowercase()) } else { self.targets.get(&self.decode(&file).to_lowercase()) };
        match t {
            Some(t) if t.labels.contains(&label) && !label.is_empty() => Some(format!("{}:{}", t.scene, self.decode(&label))),
            _ => {
                let file = if file == b"0" { self.scene.to_owned() } else { self.decode(&file) };
                c.unresolved.push(Unresolved { reference: format!("{file}:{}", self.decode(&label)), location: place.to_owned() });
                None
            }
        }
    }

    fn sound(&self, name: &str, kind: &'static str, c: &mut Collected, place: &str) -> Option<String> {
        let name = name.to_owned();
        let key = crate::movies::stem_of(&name);
        let k = c.sound_kinds.entry(key.clone()).or_insert(kind);
        if *k != kind {
            *k = "unknown";
        }
        match self.sounds.get(&key) {
            Some(id) => Some(id.clone()),
            None => {
                c.unresolved.push(Unresolved { reference: name, location: place.to_owned() });
                None
            }
        }
    }

    /// 转换一个场景。
    pub fn convert(&self, c: &mut Collected) -> Result<Scene> {
        let list = &self.ir.instructions;
        let mut scene = Scene { scene: self.scene.to_owned(), source: self.origin.to_owned(), events: Vec::new() };
        let own: BTreeSet<String> = list
            .iter()
            .filter(|i| i.opcode.operation == Operation::Data(ir::DataOperation::Record))
            .filter_map(|i| match i.args.first().map(|a| &a.value) {
                Some(Value::Text(t)) => Some(t.clone()),
                _ => None,
            })
            .collect();
        let generated = |l: &str| {
            l.strip_prefix("@b")
                .and_then(|r| r.split_once('-'))
                .is_some_and(|(id, what)| !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit()) && matches!(what, "next" | "end" | "top"))
        };
        if let Some(l) = own.iter().find(|l| generated(l)) {
            bail!("{}", trf!("脚本里的标签 {l} 和补出来的块标签同名", "the script label {l} clashes with the generated block labels"));
        }
        let plan = self.plan();
        let (mut lines, mut titles, mut choices) = (0usize, 0usize, 0usize);
        let mut speaker: Option<crate::speaker::Speaker> = None;
        // 选项：(序号, 文字, 那条 native 事件的位置)。
        let mut pending: Vec<(i64, Option<Vec<u8>>, usize)> = Vec::new();
        let mut local: HashMap<String, Vec<u8>> = HashMap::new();
        for (k, ins) in list.iter().enumerate() {
            let place = format!("{}@0x{:X}", self.origin, ins.span.offset);
            let at = toml::Value::String(format!("{}#{}", self.scene, ins.id));
            let push = |scene: &mut Scene, mut t: toml::Table| {
                t.insert("source".into(), at.clone());
                scene.events.push(t);
            };
            let native = |scene: &mut Scene, core: bool| {
                let name = ins.opcode.native_mnemonic.clone().unwrap_or_else(|| ins.opcode.operation.name().to_owned());
                let vals: Vec<toml::Value> = ins.args.iter().map(|a| toml_value(&a.value)).collect();
                let mut t = table("native", [("name", name.into()), ("args", toml::Value::Array(vals)), ("source", at.clone())]);
                if core {
                    t.insert("core".into(), true.into());
                }
                scene.events.push(t);
                scene.events.len() - 1
            };
            for e in plan.pre.get(&k).into_iter().flatten() {
                scene.events.push(e.clone());
            }
            let command = ins.opcode.namespace == "eagls.command";
            if command {
                *c.commands.entry(ins.opcode.code).or_default() += 1;
            }
            // 直线代码到头：标签、块、跳转、调用、线程。
            let breaks = ins.opcode.operation == Operation::Data(ir::DataOperation::Record)
                || Self::is_syntax(ins, b'{')
                || Self::is_syntax(ins, b'}')
                || (command && matches!(ins.opcode.code, 41 | 42 | 43 | 80 | 120..=125));
            match (ins.opcode.operation, command) {
                (Operation::Data(ir::DataOperation::Record), _) => match &ins.args.first().map(|a| &a.value) {
                    Some(Value::Text(l)) => push(&mut scene, table("label", [("name", l.clone().into())])),
                    _ => {
                        native(&mut scene, false);
                    }
                },
                (Operation::Runtime(ir::RuntimeOperation::NoOp), false) => {}
                (Operation::Text(ir::TextOperation::Configure), _) => {
                    let text = format!("{}{}", ins.opcode.native_mnemonic.as_deref().unwrap_or("#"), literal(&ins.args, 0).unwrap_or_default());
                    speaker = crate::speaker::parse_raw(&text, self.comma);
                    match &speaker {
                        Some(s) => {
                            if !c.speakers.contains_key(&s.name) {
                                let raw = crate::text::encode(&s.name, self.cp)?;
                                let name = self.markup.message(&raw).unwrap_or_else(|e| {
                                    c.text_errors.push((format!("name {}", s.name), format!("{e:#}")));
                                    Converted { text: String::new(), ..Default::default() }
                                });
                                c.texts(&name);
                                c.speakers.insert(s.name.clone(), name.text);
                            }
                        }
                        None => {
                            native(&mut scene, false);
                        }
                    }
                }
                (Operation::Text(ir::TextOperation::Show), _) => {
                    let text = ins.args.iter().find(|a| a.name == ArgName::Text).map(|a| self.raw(&a.span)).unwrap_or_default();
                    let number = ins.args.iter().find(|a| a.name == ArgName::TextId).and_then(|a| if let Value::Integer(n) = a.value { Some(n) } else { None });
                    let id = format!("m:{}:{lines}", self.scene);
                    lines += 1;
                    let mut line = Line { id: id.clone(), source: number.map_or_else(|| place.clone(), |n| format!("{place} &{n}")), ..Default::default() };
                    if let Some(s) = speaker.take() {
                        line.speaker = s.name.clone();
                        if let Some(v) = s.voice.as_deref().filter(|v| !v.is_empty())
                            && let Some(r) = self.sound(v, "voice", c, &place)
                        {
                            line.voices.push(r);
                        }
                    }
                    match self.markup.message(text) {
                        Ok(t) => {
                            c.texts(&t);
                            c.strings.lines.insert(id.clone(), t.text);
                        }
                        Err(e) => c.text_errors.push((id.clone(), format!("{e:#}"))),
                    }
                    c.lines.push(line);
                    push(&mut scene, table("line", [("id", id.into())]));
                }
                (Operation::Storage(StorageOperation::Store), false) => match assignment(ins) {
                    Some((var, op, value)) => {
                        c.var(&var, &var);
                        push(&mut scene, table("set", [("var", var.into()), ("operator", op.into()), ("value", value.into())]));
                    }
                    None => {
                        native(&mut scene, false);
                    }
                },
                (Operation::ControlFlow(ir::ControlFlowOperation::Halt), false) => push(&mut scene, table("end", [])),
                (_, true) => self.command(ins, k, &plan, &mut scene, c, &mut local, &mut pending, &mut titles, &mut choices, &place)?,
                _ => {
                    native(&mut scene, plan.core[k]);
                }
            }
            if breaks {
                local.clear();
            }
            for e in plan.post.get(&k).into_iter().flatten() {
                scene.events.push(e.clone());
            }
        }
        // 没被 72 用掉的选项文字：native 不带 core。
        for (_, _, e) in pending {
            scene.events[e].remove("core");
        }
        Ok(scene)
    }

    #[allow(clippy::too_many_arguments)]
    fn command(
        &self, ins: &ir::Instruction, k: usize, plan: &Plan, scene: &mut Scene, c: &mut Collected, local: &mut HashMap<String, Vec<u8>>,
        pending: &mut Vec<(i64, Option<Vec<u8>>, usize)>, titles: &mut usize, choices: &mut usize, place: &str,
    ) -> Result<()> {
        let at = toml::Value::String(format!("{}#{}", self.scene, ins.id));
        let push = |scene: &mut Scene, mut t: toml::Table| {
            t.insert("source".into(), at.clone());
            scene.events.push(t);
        };
        let native = |scene: &mut Scene, core: bool| {
            let name = ins.opcode.native_mnemonic.clone().unwrap_or_else(|| ins.opcode.operation.name().to_owned());
            let vals: Vec<toml::Value> = ins.args.iter().map(|a| toml_value(&a.value)).collect();
            let mut t = table("native", [("name", name.into()), ("args", toml::Value::Array(vals)), ("source", at.clone())]);
            if core {
                t.insert("core".into(), true.into());
            }
            scene.events.push(t);
            scene.events.len() - 1
        };
        let code = ins.opcode.code;
        // 写字符串变量的命令：更新直线代码里记的值。
        if STRING_WRITERS.contains(&code) {
            match ins.args.first().map(|a| str_arg(self.raw(&a.span), self.markup.lead)) {
                Some(Str::Lit(name)) => {
                    let key = String::from_utf8_lossy(&name).to_lowercase();
                    match (code, self.string(ins, 1, local)) {
                        (52, Some(v)) if ins.args.len() == 2 => {
                            local.insert(key, v);
                        }
                        _ => {
                            local.remove(&key);
                        }
                    }
                }
                _ => local.clear(),
            }
        }
        match code {
            41 | 42 => match self.jump(ins, local, c, place) {
                Some(target) => push(scene, table(if code == 41 { "goto" } else { "call" }, [("target", target.into())])),
                None => {
                    native(scene, false);
                }
            },
            43 => push(scene, table("return", [])),
            46 => match self.lit_int(ins, 0).filter(|ms| *ms >= 0) {
                Some(ms) if ins.args.len() == 1 => push(scene, table("wait", [("ms", ms.into())])),
                _ => {
                    native(scene, false);
                }
            },
            30 => push(scene, table("wait", [("until", "click".into())])),
            40 | 144 | 196 => push(scene, table("save_point", [])),
            47 => match self.string(ins, 0, local) {
                Some(t) => {
                    let id = format!("t:{}:{titles}", self.scene);
                    *titles += 1;
                    let t = self.markup.plain(&t);
                    c.strings.titles.insert(id.clone(), t.text);
                    push(scene, table("title", [("id", id.into())]));
                }
                None => {
                    native(scene, false);
                }
            },
            52 | 55 => {
                let var = match self.arg_raw(ins, 0).map(|r| str_arg(r, self.markup.lead)) {
                    Some(Str::Lit(name)) => var_id(&self.decode(&name)),
                    _ => None,
                };
                let value: Option<toml::Value> =
                    if code == 52 { self.string(ins, 1, local).map(|v| self.decode(&v).into()) } else { self.lit_int(ins, 1).map(Into::into) };
                match (var, value) {
                    (Some(var), Some(value)) if ins.args.len() == 2 => {
                        c.var(&var, &var);
                        push(scene, table("set", [("var", var.into()), ("operator", "=".into()), ("value", value)]));
                    }
                    _ => {
                        native(scene, false);
                    }
                }
            }
            50 => {
                if let Some(Str::Lit(name)) = self.arg_raw(ins, 0).map(|r| str_arg(r, self.markup.lead))
                    && let Some(id) = var_id(&self.decode(&name))
                {
                    c.var(&id, &self.decode(&name));
                }
                native(scene, false);
            }
            100 => {
                // 方式（逆向笔记 §9.6）：0 放一遍、1 循环、3 立即停、4 淡出 2000 毫秒、5 淡入 2000 毫秒放一遍、6 淡入循环；2 的入口不明。
                let (mode, channel) = (self.lit_int(ins, 1), self.lit_int(ins, 2));
                let kind = channel.and_then(channel_kind);
                let name = self.string(ins, 0, local);
                let ev = |resource: Option<String>, looping: bool, fade: Option<i64>| {
                    let mut t = if kind == Some("bgm") { table("music", []) } else { table("sound", [("channel", channel.unwrap_or(0).into())]) };
                    if let Some(r) = resource {
                        t.insert("resource".into(), r.into());
                        t.insert("loop".into(), looping.into());
                    }
                    if let Some(f) = fade {
                        t.insert("fade_ms".into(), f.into());
                    }
                    t
                };
                match (mode, kind) {
                    (Some(m @ (0 | 1 | 5 | 6)), Some(kind)) => {
                        match name.filter(|n| !n.is_empty()).and_then(|n| self.sound(&self.decode(&n), kind, c, place)) {
                            Some(r) => push(scene, ev(Some(r), matches!(m, 1 | 6), matches!(m, 5 | 6).then_some(2000))),
                            None => {
                                native(scene, false);
                            }
                        }
                    }
                    (Some(3), Some(_)) => push(scene, ev(None, false, None)),
                    (Some(4), Some(_)) => push(scene, ev(None, false, Some(2000))),
                    _ => {
                        native(scene, false);
                    }
                }
            }
            61 => match self.string(ins, 1, local) {
                Some(name) => {
                    let name = self.decode(&name);
                    let file = name.rsplit(['\\', '/']).next().unwrap_or(&name).to_lowercase();
                    match self.movies.get(&file) {
                        Some(id) => push(scene, table("movie", [("resource", id.clone().into())])),
                        None => {
                            c.unresolved.push(Unresolved { reference: name, location: place.to_owned() });
                            native(scene, false);
                        }
                    }
                }
                None => {
                    native(scene, false);
                }
            },
            71 => {
                // 选项的第一段文字；由后面的 72 写成 choice，这条留作保真（core）。
                let k_ = self.lit_int(ins, 0);
                let text = self.string(ins, 1, local);
                let e = native(scene, k_.is_some() && text.is_some());
                if let Some(n) = k_ {
                    pending.push((n, text, e));
                }
            }
            72 => {
                let dest = match self.int(ins, 0) {
                    Some(Int::Var(v)) => Some(v),
                    _ => None,
                };
                let ok = !pending.is_empty() && pending.iter().all(|(_, t, _)| t.is_some());
                match dest.filter(|_| ok) {
                    Some(var) => {
                        let id = format!("c:{}:{choices}", self.scene);
                        *choices += 1;
                        c.var(&var, &var);
                        let mut options = Vec::new();
                        for (n, text, _) in pending.drain(..) {
                            let oid = format!("{id}/{n}");
                            let t = self.markup.plain(&text.unwrap_or_default());
                            c.strings.choices.insert(oid.clone(), t.text);
                            // 选中的按钮的序号（71 的第一个参数）写进结果变量（old 0x433CE0）。
                            let mut set = toml::Table::new();
                            set.insert("var".into(), var.clone().into());
                            set.insert("operator".into(), "=".into());
                            set.insert("value".into(), n.into());
                            let mut o = toml::Table::new();
                            o.insert("id".into(), oid.into());
                            o.insert("set".into(), toml::Value::Array(vec![toml::Value::Table(set)]));
                            options.push(toml::Value::Table(o));
                        }
                        push(scene, table("choice", [("id", id.into()), ("options", toml::Value::Array(options))]));
                    }
                    None => {
                        for (_, _, e) in pending.drain(..) {
                            scene.events[e].remove("core");
                        }
                        native(scene, false);
                    }
                }
            }
            // 空操作（逆向笔记 §3.7、§3.9）：没有要表达的效果。
            101 | 148 | 194 => {
                native(scene, true);
            }
            _ => {
                native(scene, plan.core[k]);
            }
        }
        Ok(())
    }
}

/// 参数里的字面文字。
fn literal(args: &[ir::Arg], k: usize) -> Option<&str> {
    match &args.get(k)?.value {
        Value::Text(t) => Some(t),
        _ => None,
    }
}

/// IR 值 → TOML 值（整数、文字照写，其余写成反汇编的写法）。
fn toml_value(v: &Value) -> toml::Value {
    match v {
        Value::Integer(i) => toml::Value::Integer(*i),
        Value::Text(t) => toml::Value::String(t.clone()),
        other => toml::Value::String(other.disassembly()),
    }
}

#[cfg(test)]
#[path = "../test/port_scene.rs"]
mod tests;
