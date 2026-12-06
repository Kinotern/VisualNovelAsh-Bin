//! KCS 的表达式写法：把栈机指令折成人能读的语句，同时保证能原样编回去（逐字节相同）。
//!
//! 栈机里一个值由某条指令压栈、再由后面某条指令的“弹栈操作数”取走。表达式写法把取走它的那个操作数
//! 直接写成产生它的指令：
//!
//! ```text
//!     local_addr 12                      ┐
//!     push_addr k6[pop:0xC]              │      if not native71(push_addr(l12:k6)) goto @L2
//!     native id=71 args=4                │  →
//!     jz @L2                             ┘
//! ```
//!
//! | 写法 | 指令 |
//! |---|---|
//! | `(a + b)` `(a == b)` …  | 二元运算 01–07、09–0B、0D–14 |
//! | `a = b` `a += b` …（嵌套时加括号） | 赋值 15、复合赋值 1B–24 |
//! | `++a` `a--` … | 16–19 |
//! | `@fn_01FE(x, y)` | 先压 x、y，再 `call @fn_01FE args=8` |
//! | `native71(x)` | 先压 x，再 `native id=71 args=4` |
//! | `名字(操作数, …)` | 其他指令（`not(x)`、`u32_to_f32(x)`、`index_addr(a, b)` …） |
//! | `&l12` | `local_addr 12`（局部变量 12 的地址） |
//! | `if not E goto @L` / `if E goto @L` / `goto @L` | 算 E，再 `jz` / `jnz`；`jump` |
//! | `switch E` / `drop E` | 算 E，再 `switch_pop` / `drop` |
//!
//! 变量：`g4`（存储区 0x4）、`x9C`（外部共享区 0x9C，地址最高位为 1）用文件头 `.var` 声明的类型；
//! `l28` 是局部变量（`local_addr 28` 取地址再按函数开头 `.locals` 声明的类型取值）。类型和声明的不同时写 `g4:i32`。
//!
//! 弹栈操作数里的子表达式写在花括号里：`{E}`、`i32{E}`（带类型）、`i32*{E}`（弹出地址再取值）、`{E :0xC}`（弹栈操作数里
//! 照样占位的 4 字节值）。能推出来的都不写：类型默认和另一个操作数相同（没有时是 u32），占位值默认 0
//!（子表达式是 `&lN` 时默认 N）；子表达式本身是括号 / 调用形式且什么都不用写时，花括号也省掉。
//! 操作数按顺序弹栈（第一个操作数取栈顶），所以写在左边的子表达式是后算的。

use std::collections::HashMap;
use std::fmt::Write as _;

use anyhow::{Context, Result, bail, ensure};

use super::syntax::{operand, parse_operand, parse_type, type_name, uint};
use super::{OPS, Operand};

/// 二元运算：opcode → 符号。
const BINARY: [(u8, &str); 18] = [
    (0x01, "+"),
    (0x02, "-"),
    (0x03, "*"),
    (0x04, "/"),
    (0x05, "%"),
    (0x06, "&"),
    (0x07, "|"),
    (0x09, "^"),
    (0x0A, "<<"),
    (0x0B, ">>"),
    (0x0D, "&&"),
    (0x0E, "||"),
    (0x0F, ">"),
    (0x10, "<"),
    (0x11, ">="),
    (0x12, "<="),
    (0x13, "=="),
    (0x14, "!="),
];

/// 赋值：opcode → 符号。
const ASSIGN: [(u8, &str); 11] =
    [(0x15, "="), (0x1B, "%="), (0x1C, "&="), (0x1D, "*="), (0x1E, "+="), (0x1F, "-="), (0x20, "/="), (0x21, "<<="), (0x22, ">>="), (0x23, "^="), (0x24, "|=")];

const fn sort_by_len<const N: usize>(mut ops: [(u8, &'static str); N]) -> [(u8, &'static str); N] {
    let mut i = 1;
    while i < N {
        let mut j = i;
        while j > 0 && ops[j - 1].1.len() < ops[j].1.len() {
            let tmp = ops[j - 1];
            ops[j - 1] = ops[j];
            ops[j] = tmp;
            j -= 1;
        }
        i += 1;
    }
    ops
}

const ASSIGN_BY_LEN: [(u8, &str); ASSIGN.len()] = sort_by_len(ASSIGN);

const IN_PARENS_OPS: [(u8, &str); ASSIGN.len() + BINARY.len()] = {
    let mut all = [(0u8, ""); ASSIGN.len() + BINARY.len()];
    let mut i = 0;
    while i < ASSIGN.len() {
        all[i] = ASSIGN[i];
        i += 1;
    }
    let mut j = 0;
    while j < BINARY.len() {
        all[ASSIGN.len() + j] = BINARY[j];
        j += 1;
    }
    sort_by_len(all)
};

const CALL: u8 = 0x2A;
const NATIVE: u8 = 0x2B;
const PUSH: u8 = 0x25;
const JZ: u8 = 0x27;
const JNZ: u8 = 0x28;
const JUMP: u8 = 0x29;
const DROP: u8 = 0x2D;
const SWITCH: u8 = 0x33;
const LOCAL: u8 = 0x3D;
pub(super) const RESET: u8 = 0x3C;
const POP: u8 = Operand::POP;
const MEM: u8 = Operand::MEM;
const U32: u8 = Operand::IMM;

fn binary(op: u8) -> Option<&'static str> {
    BINARY.iter().find(|(o, _)| *o == op).map(|(_, s)| *s)
}

fn assign(op: u8) -> Option<&'static str> {
    ASSIGN.iter().find(|(o, _)| *o == op).map(|(_, s)| *s)
}

/// 类型部分（去掉取内存、弹栈两位）。
fn ty(flag: u8) -> u8 {
    flag & !(POP | MEM)
}

// ---------------------------------------------------------------- 变量名

/// 存储区地址的名字：`g4`，外部共享区（最高位为 1）`x9C`。
pub(super) fn global_name(addr: u32) -> String {
    if addr & 0x8000_0000 != 0 { format!("x{:X}", addr & 0x7FFF_FFFF) } else { format!("g{addr:X}") }
}

/// `g4` / `x9C` → 地址。
pub(super) fn parse_global(name: &str) -> Option<u32> {
    let (high, hex) = match name.as_bytes().first()? {
        b'g' => (0, &name[1..]),
        b'x' => (0x8000_0000, &name[1..]),
        _ => return None,
    };
    if hex.is_empty() || !hex.bytes().all(|b| b.is_ascii_digit() || (b'A'..=b'F').contains(&b)) {
        return None;
    }
    u32::from_str_radix(hex, 16).ok().filter(|v| v & 0x8000_0000 == 0).map(|v| v | high)
}

/// 变量声明：存储区变量（文件头 `.var`）与当前函数的局部变量（`.locals`）的类型。
#[derive(Default)]
pub(super) struct Ctx {
    pub globals: HashMap<u32, u8>,
    pub locals: HashMap<u32, u8>,
}

impl Ctx {
    /// 写一个存储区操作数（不弹栈的 `类型[地址]`）：`g4`，类型和声明的不同时 `g4:i32`。
    pub fn global_token(&self, o: Operand) -> String {
        let name = global_name(o.value);
        match self.globals.get(&o.value) {
            Some(&d) if d == ty(o.flag) => name,
            _ => format!("{name}:{}", type_name(ty(o.flag))),
        }
    }

    /// `g4` / `g4:i32` → 操作数；不是变量名返回 None，名字对但没声明类型时报错。
    pub fn resolve(&self, tok: &str) -> Result<Option<Operand>> {
        let (name, explicit) = match tok.split_once(':') {
            Some((n, t)) => (n, Some(t)),
            None => (tok, None),
        };
        let Some(addr) = parse_global(name) else { return Ok(None) };
        let t = match explicit {
            Some(t) => parse_type(t).with_context(|| trf!("未知类型“{t}”", "unknown type \"{t}\""))?,
            None => *self.globals.get(&addr).with_context(|| trf!("变量 {name} 没有在 .var 里声明类型", "variable {name} has no type declared in .var"))?,
        };
        Ok(Some(Operand { flag: t | MEM, value: addr }))
    }

    /// 一个操作数原写法（含变量名）的类型部分。
    fn token_type(&self, tok: &str) -> Option<u8> {
        if let Ok(Some(o)) = self.resolve(tok) {
            return Some(ty(o.flag));
        }
        parse_operand(tok, &mut |_| Ok(0)).ok().map(|o| ty(o.flag))
    }
}

/// 一条指令的文字形式：opcode + 各操作数（原写法，存储区操作数已换成变量名，不带 `args=` 这类名字）+ 原始操作数。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Raw {
    pub op: u8,
    pub toks: Vec<String>,
    pub args: Vec<Operand>,
}

/// 指令压不压一个值到栈上；`call_pushes` 回答 call 的目标函数有没有返回值。
fn pushes(r: &Raw, call_pushes: &dyn Fn(&Raw) -> bool) -> bool {
    match r.op {
        0x01..=0x24 | PUSH | 0x2E | 0x2F | 0x36..=0x39 | 0x3A | LOCAL | 0x3E => true,
        // native 的返回由宿主决定；当作压值，后面紧跟 reset_stack 时就只是一条调用语句。
        NATIVE => true,
        CALL => call_pushes(r),
        _ => false,
    }
}

/// call / native 从栈上取的参数个数（参数字节数是 4 的倍数的直接值，且两个操作数都不弹栈）。
/// 只影响写法：折不成的保持一行一条，折好的逐行编回去比对过（见 [`emit`]）。
fn stack_args(r: &Raw) -> Option<usize> {
    if !matches!(r.op, CALL | NATIVE) || r.args.iter().any(|a| a.flag != U32) {
        return None;
    }
    let bytes = r.args[1].value;
    bytes.is_multiple_of(4).then_some(bytes as usize / 4)
}

/// 隐含弹出一个值的指令（操作数里没写 pop）。
fn implicit_pop(op: u8) -> bool {
    matches!(op, JZ | JNZ | SWITCH | DROP)
}

/// 表达式树：一条指令 + 它取走的值（按指令顺序）。
#[derive(Debug)]
struct Node<'a> {
    raw: &'a Raw,
    kids: Vec<Node<'a>>,
}

impl Node<'_> {
    fn is_bare_push(&self) -> bool {
        self.raw.op == PUSH && self.kids.is_empty() && self.raw.args[0].flag & POP == 0
    }

    /// `local_addr N`（N 是普通直接值）。
    fn local(&self) -> Option<u32> {
        (self.raw.op == LOCAL && self.kids.is_empty() && self.raw.args[0].flag == U32).then(|| self.raw.args[0].value)
    }
}

/// 输出的一行：表达式写法的文字（`None` = 原写法的一条指令）、覆盖的指令条数（不含后面的 reset_stack）、
/// 后面有没有 reset_stack、是不是“表达式语句”（这种行后面默认跟 reset_stack）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Line {
    pub text: Option<String>,
    pub count: usize,
    pub reset: bool,
    pub stmt: bool,
}

fn for_each_tree<'a>(seg: &'a [Raw], call_pushes: &dyn Fn(&Raw) -> bool, mut on_item: impl FnMut(Option<Node<'a>>)) {
    let mut pending: Vec<Node<'a>> = Vec::new();
    for r in seg {
        if r.op == RESET {
            for n in pending.drain(..) {
                on_item(Some(n));
            }
            on_item(None);
            continue;
        }
        let pops = r.args.iter().filter(|a| a.flag & POP != 0).count();
        let need = pops + stack_args(r).unwrap_or(0) + usize::from(implicit_pop(r.op));
        // 只在能整体折叠时折：要的值都在 pending 顶上。pop_store、store_block、return、case 保持原写法。
        let foldable =
            !(matches!(r.op, CALL | NATIVE) && stack_args(r).is_none()) && !matches!(r.op, 0x26 | 0x30 | 0x2C | 0x34 | 0x35) && need <= pending.len();
        let node = if foldable {
            Node { raw: r, kids: pending.split_off(pending.len() - need) }
        } else {
            for n in pending.drain(..) {
                on_item(Some(n));
            }
            Node { raw: r, kids: Vec::new() }
        };
        if foldable && pushes(r, call_pushes) {
            pending.push(node);
        } else {
            // 不压值的指令就是一条语句：之前没被取走的值先各成一行（保持指令顺序）。
            for n in pending.drain(..) {
                on_item(Some(n));
            }
            on_item(Some(node));
        }
    }
    for n in pending.drain(..) {
        on_item(Some(n));
    }
}

/// 第一遍仅沿表达式树统计局部变量的类型票数，不格式化文本也不做回编核对。
pub(super) fn collect_locals(seg: &[Raw], call_pushes: &dyn Fn(&Raw) -> bool, seen: &mut HashMap<u32, HashMap<u8, usize>>) {
    for_each_tree(seg, call_pushes, |item| {
        let Some(n) = item else { return };
        if !readable(&n) || (n.raw.op == PUSH && n.kids.is_empty()) {
            return;
        }
        collect_root(&n, seen);
    });
}

fn collect_root(n: &Node<'_>, seen: &mut HashMap<u32, HashMap<u8, usize>>) {
    match n.raw.op {
        JZ | JNZ | SWITCH | DROP => collect_expr(&n.kids[0], seen),
        JUMP => {}
        PUSH => collect_arg(n, 0, n.kids.first(), seen),
        _ => collect_bare(n, seen),
    }
}

fn collect_expr(n: &Node<'_>, seen: &mut HashMap<u32, HashMap<u8, usize>>) {
    if n.is_bare_push() {
        return;
    }
    if n.raw.op == PUSH && n.kids.len() == 1 && n.raw.args[0].flag & POP != 0 {
        collect_arg(n, 0, n.kids.first(), seen);
        return;
    }
    collect_bare(n, seen);
}

fn collect_arg(n: &Node<'_>, k: usize, kid: Option<&Node<'_>>, seen: &mut HashMap<u32, HashMap<u8, usize>>) {
    let Some(c) = kid else { return };
    let a = n.raw.args[k];
    if is_local(n, k, kid) {
        *seen.entry(a.value).or_default().entry(ty(a.flag)).or_default() += 1;
        return;
    }
    collect_expr(c, seen);
}

fn collect_bare(n: &Node<'_>, seen: &mut HashMap<u32, HashMap<u8, usize>>) {
    let r = n.raw;
    if n.local().is_some() {
        return;
    }
    if matches!(r.op, CALL | NATIVE) && call_form(n) {
        for k in &n.kids {
            collect_expr(k, seen);
        }
        return;
    }
    let implicit = if n.kids.is_empty() { 0 } else { usize::from(implicit_pop(r.op)) };
    let stack = if call_form(n) { n.kids.len() } else { 0 };
    let pop_kids = n.kids.get(stack..n.kids.len().saturating_sub(implicit)).unwrap_or_default();
    let mut pop_idx = 0usize;
    for (k, a) in r.args.iter().enumerate() {
        if a.flag & POP != 0 {
            let kid = pop_kids.len().checked_sub(1 + pop_idx).and_then(|j| pop_kids.get(j));
            collect_arg(n, k, kid, seen);
            pop_idx += 1;
        }
    }
}

/// 折叠一段（中间没有标签的）指令。
pub(super) fn fold(seg: &[Raw], call_pushes: &dyn Fn(&Raw) -> bool, ctx: &Ctx) -> Vec<Line> {
    let mut out: Vec<Line> = Vec::new();
    for_each_tree(seg, call_pushes, |item| match item {
        Some(n) => emit(&mut out, &n, ctx),
        None => match out.last_mut() {
            Some(l) if !l.reset => l.reset = true,
            _ => out.push(Line { text: None, count: 1, reset: false, stmt: false }),
        },
    });
    out
}

fn count(n: &Node<'_>) -> usize {
    1 + n.kids.iter().map(count).sum::<usize>()
}

/// 这个节点写成表达式比原写法好读吗（有子表达式，或本身就是运算 / 赋值 / 调用 / 跳转 / 取局部地址）。
fn readable(n: &Node<'_>) -> bool {
    let op = n.raw.op;
    !n.kids.is_empty()
        || binary(op).is_some()
        || assign(op).is_some()
        || (0x16..=0x19).contains(&op)
        || call_form(n)
        || (op == JUMP && n.raw.args[0].flag == U32)
        || n.local().is_some()
}

/// call / native 写成 `名字(参数…)`：参数个数确定且正好都折进来了。
fn call_form(n: &Node<'_>) -> bool {
    stack_args(n.raw).is_some_and(|k| k == n.kids.len())
}

/// 一棵树成一行；写出来编不回同样的指令（不该发生，保险）就拆成一行一条。
fn emit(out: &mut Vec<Line>, n: &Node<'_>, ctx: &Ctx) {
    let total = count(n);
    let raw_lines = |out: &mut Vec<Line>| out.extend((0..total).map(|_| Line { text: None, count: 1, reset: false, stmt: false }));
    if !readable(n) || (n.raw.op == PUSH && n.kids.is_empty()) {
        return raw_lines(out);
    }
    let (text, stmt) = root(n, ctx);
    let mut want = Vec::with_capacity(total);
    flatten(n, &mut want);
    match parse_statement(&text, ctx) {
        Ok((got, s)) if s == stmt && got.len() == want.len() && got.iter().zip(&want).all(|((op, toks), r)| *op == r.op && *toks == r.toks) => {
            out.push(Line { text: Some(text), count: total, reset: false, stmt });
        }
        _ => raw_lines(out),
    }
}

fn flatten<'a>(n: &Node<'a>, out: &mut Vec<&'a Raw>) {
    for k in &n.kids {
        flatten(k, out);
    }
    out.push(n.raw);
}

/// 行首形式（赋值、自增不加外层括号；push 写成 `push X`）；第二项：是不是表达式语句。
fn root(n: &Node<'_>, ctx: &Ctx) -> (String, bool) {
    let r = n.raw;
    match r.op {
        JZ => (format!("if not {} goto {}", expr(&n.kids[0], ctx), r.toks[0]), false),
        JNZ => (format!("if {} goto {}", expr(&n.kids[0], ctx), r.toks[0]), false),
        JUMP => (format!("goto {}", r.toks[0]), false),
        SWITCH => (format!("switch {}", expr(&n.kids[0], ctx),), false),
        DROP => (format!("drop {}", expr(&n.kids[0], ctx)), false),
        PUSH => (format!("push {}", arg(n, 0, n.kids.first(), &[n.kids.first()], ctx, true)), false),
        _ => (bare(n, ctx), true),
    }
}

/// 子表达式位置的写法（赋值、自增加括号；push 一个弹栈操作数写成那个操作数，如 `sf32*{…}`、`l12`）。
fn expr(n: &Node<'_>, ctx: &Ctx) -> String {
    if n.is_bare_push() {
        return n.raw.toks[0].clone();
    }
    if n.raw.op == PUSH && n.kids.len() == 1 && n.raw.args[0].flag & POP != 0 {
        return arg(n, 0, n.kids.first(), &[n.kids.first()], ctx, true);
    }
    let s = bare(n, ctx);
    if assign(n.raw.op).is_some() || (0x16..=0x19).contains(&n.raw.op) { format!("({s})") } else { s }
}

/// 弹栈操作数 k 是不是局部变量（取 local_addr N 的地址再取值、占位值也是 N）。
fn is_local(n: &Node<'_>, k: usize, kid: Option<&Node<'_>>) -> bool {
    let a = n.raw.args[k];
    a.flag & MEM != 0 && a.flag & POP != 0 && kid.and_then(Node::local) == Some(a.value)
}

/// 弹栈操作数不写类型时的默认类型：index_addr 是 u32；两个操作数的指令跟另一个操作数相同
///（另一个不弹栈，或是局部变量——它们的类型写在字面上）；否则 u32。
fn default_type(n: &Node<'_>, k: usize, kids: &[Option<&Node<'_>>]) -> u8 {
    if n.raw.op == 0x3E || n.raw.args.len() != 2 {
        return U32;
    }
    let j = 1 - k;
    let s = n.raw.args[j];
    if s.flag & POP == 0 || is_local(n, j, kids[j]) { ty(s.flag) } else { U32 }
}

/// 弹栈操作数不写占位值时的默认值（编译器留下的值）：子表达式是 `&lN` 时 N，是乘法 `(a * b)` 时 b 操作数的 4 字节值，否则 0。
fn default_payload(c: &Node<'_>) -> u32 {
    if let Some(off) = c.local() {
        return off;
    }
    match (c.raw.op, c.raw.args.first(), c.raw.args.get(1)) {
        // 乘法：左边不弹栈时是右操作数的 4 字节值。
        (0x03, Some(a), Some(b)) if a.flag & POP == 0 => b.value,
        _ => 0,
    }
}

/// 第 k 个操作数：弹栈且有子表达式时写子表达式，否则原写法。`wrap`：不许省掉花括号（push 的操作数）。
fn arg(n: &Node<'_>, k: usize, kid: Option<&Node<'_>>, kids: &[Option<&Node<'_>>], ctx: &Ctx, wrap: bool) -> String {
    let a = n.raw.args[k];
    let Some(c) = kid else { return n.raw.toks[k].clone() };
    let deref = a.flag & MEM != 0;
    let t = ty(a.flag);
    if is_local(n, k, kid) {
        let off = a.value;
        return match ctx.locals.get(&off) {
            Some(&d) if d == t => format!("l{off}"),
            _ => format!("l{off}:{}", type_name(t)),
        };
    }
    let (dt, dp) = (default_type(n, k, kids), default_payload(c));
    let inner = expr(c, ctx);
    if !wrap && !deref && t == dt && a.value == dp && !c.is_bare_push() {
        return inner;
    }
    let mut s = String::new();
    if t != dt {
        s.push_str(&type_name(t));
    }
    if deref {
        s.push('*');
    }
    s.push('{');
    s.push_str(&inner);
    if a.value != dp {
        let _ = write!(s, " :0x{:X}", a.value);
    }
    s.push('}');
    s
}

/// 不加外层括号的写法。
fn bare(n: &Node<'_>, ctx: &Ctx) -> String {
    let r = n.raw;
    if let Some(off) = n.local() {
        return format!("&l{off}");
    }
    // 弹栈操作数配子表达式：第一个弹栈操作数取栈顶（= 最后算的那个子表达式）。
    let slots: Vec<usize> = r.args.iter().enumerate().filter(|(_, a)| a.flag & POP != 0).map(|(k, _)| k).collect();
    let implicit = if n.kids.is_empty() { 0 } else { usize::from(implicit_pop(r.op)) };
    let stack = if call_form(n) { n.kids.len() } else { 0 };
    let pop_kids = n.kids.get(stack..n.kids.len().saturating_sub(implicit)).unwrap_or_default();
    let kid_of = |k: usize| -> Option<&Node<'_>> {
        let i = slots.iter().position(|&s| s == k)?;
        pop_kids.len().checked_sub(1 + i).and_then(|j| pop_kids.get(j))
    };
    let kids: Vec<Option<&Node<'_>>> = (0..r.args.len()).map(kid_of).collect();
    let a = |k: usize| arg(n, k, kids[k], &kids, ctx, false);
    if let Some(sym) = binary(r.op) {
        return format!("({} {sym} {})", a(0), a(1));
    }
    if let Some(sym) = assign(r.op) {
        return format!("{} {sym} {}", a(0), a(1));
    }
    match r.op {
        0x16 => return format!("++{}", a(0)),
        0x17 => return format!("--{}", a(0)),
        0x18 => return format!("{}++", a(0)),
        0x19 => return format!("{}--", a(0)),
        CALL | NATIVE if call_form(n) => {
            let args: Vec<String> = n.kids.iter().map(|k| expr(k, ctx)).collect();
            let callee = if r.op == CALL { r.toks[0].clone() } else { format!("native{}", r.toks[0]) };
            return format!("{callee}({})", args.join(", "));
        }
        _ => {}
    }
    let name = OPS[usize::from(r.op)].0;
    let args: Vec<String> = (0..r.args.len()).map(a).collect();
    format!("{name}({})", args.join(", "))
}

// ---------------------------------------------------------------- 解析

/// 一条表达式语句 → 指令序列（opcode + 操作数原写法），按执行顺序；第二项：是不是表达式语句
///（是的话调用方在后面补 reset_stack，除非行尾写了 `stack=keep`）。
pub(super) fn parse_statement(src: &str, ctx: &Ctx) -> Result<(Vec<Insn>, bool)> {
    let mut p = Parser { s: src.trim(), i: 0, ctx };
    let mut out = Vec::new();
    let mut stmt = false;
    if p.word("if") {
        let negate = p.word("not");
        let e = p.expr()?;
        ensure!(p.word("goto"), "{}", tr!("if 后面要写 goto @标签", "if must be followed by goto @label"));
        let target = p.operand_token()?;
        e.emit(&mut out, ctx);
        out.push((if negate { JZ } else { JNZ }, vec![target]));
    } else if p.word("goto") {
        let target = p.operand_token()?;
        out.push((JUMP, vec![target]));
    } else if p.word("switch") {
        p.expr()?.emit(&mut out, ctx);
        out.push((SWITCH, Vec::new()));
    } else if p.word("drop") {
        p.expr()?.emit(&mut out, ctx);
        out.push((DROP, Vec::new()));
    } else if p.word("push") {
        let a = p.arg()?;
        Expr { op: PUSH, args: vec![a], stack: Vec::new() }.emit(&mut out, ctx);
    } else {
        p.root()?.emit(&mut out, ctx);
        stmt = true;
    }
    p.ws();
    ensure!(p.i == p.s.len(), "{}", trf!("无法解析“{}”", "cannot parse \"{}\"", &p.s[p.i..]));
    Ok((out, stmt))
}

/// 解析出的一条指令：opcode + 操作数原写法。
pub(super) type Insn = (u8, Vec<String>);

/// 解析出的表达式：一条指令 + 操作数（可能带子表达式）+ call / native 的栈参数。
struct Expr {
    op: u8,
    args: Vec<Arg>,
    stack: Vec<Expr>,
}

enum Arg {
    /// 原写法的操作数（不弹栈，或弹栈但没写子表达式，如 `i32(pop)`）。
    Tok(String),
    /// 弹栈操作数配子表达式：类型（None = 默认）、是否取内存、占位值（None = 默认）、子表达式。
    /// `local`：写成 lN 的局部变量；`braced`：写了花括号（没写花括号的是“省掉一切”的括号 / 调用形式）。
    Pop { ty: Option<u8>, deref: bool, payload: Option<u32>, kid: Box<Expr>, local: bool, braced: bool },
}

impl Expr {
    fn local(&self) -> Option<u32> {
        match (self.op, self.args.as_slice(), self.stack.is_empty()) {
            (LOCAL, [Arg::Tok(t)], true) => super::syntax::int(t).ok().filter(|v| uint(*v) == *t),
            _ => None,
        }
    }

    /// 和打印时的 default_payload 相同：`&lN` 是 N，乘法是 b 操作数的 4 字节值，否则 0。
    fn default_payload(&self, ctx: &Ctx) -> u32 {
        if let Some(off) = self.local() {
            return off;
        }
        let value = |a: &Arg| match a {
            Arg::Tok(t) => match ctx.resolve(t) {
                Ok(Some(o)) => o.value,
                _ => parse_operand(t, &mut |_| Ok(0)).map_or(0, |o| o.value),
            },
            Arg::Pop { payload: Some(p), .. } => *p,
            Arg::Pop { payload: None, kid, .. } => kid.default_payload(ctx),
        };
        let pops = |a: &Arg| match a {
            Arg::Tok(t) => !matches!(ctx.resolve(t), Ok(Some(_))) && parse_operand(t, &mut |_| Ok(0)).is_ok_and(|o| o.flag & POP != 0),
            Arg::Pop { .. } => true,
        };
        match (self.op, self.args.first(), self.args.get(1)) {
            (0x03, Some(a), Some(b)) if !pops(a) => value(b),
            _ => 0,
        }
    }

    /// 按执行顺序写出指令：栈参数（顺序）→ 弹栈操作数的子表达式（倒序：最后一个弹栈操作数的先算）→ 自己。
    fn emit(self, out: &mut Vec<(u8, Vec<String>)>, ctx: &Ctx) {
        // 默认类型要看另一个操作数（不弹栈的那个）的写法。
        let sibling: Vec<Option<u8>> = self
            .args
            .iter()
            .map(|a| match a {
                Arg::Tok(t) => ctx.token_type(t),
                Arg::Pop { local: true, ty, .. } => *ty,
                Arg::Pop { .. } => None,
            })
            .collect();
        let index = self.op == 0x3E;
        let n = self.args.len();
        for s in self.stack {
            s.emit(out, ctx);
        }
        let mut toks = Vec::new();
        let mut kids = Vec::new();
        for (k, a) in self.args.into_iter().enumerate() {
            match a {
                Arg::Tok(t) => toks.push(t),
                Arg::Pop { ty, deref, payload, kid, .. } => {
                    let dt = if n == 2 && !index { sibling[1 - k].unwrap_or(U32) } else { U32 };
                    let flag = ty.unwrap_or(dt) | POP | if deref { MEM } else { 0 };
                    let value = payload.unwrap_or_else(|| kid.default_payload(ctx));
                    toks.push(operand(Operand { flag, value }, None));
                    kids.push(*kid);
                }
            }
        }
        for k in kids.into_iter().rev() {
            k.emit(out, ctx);
        }
        out.push((self.op, toks));
    }
}

struct Parser<'a> {
    s: &'a str,
    i: usize,
    ctx: &'a Ctx,
}

impl Parser<'_> {
    fn rest(&self) -> &str {
        &self.s[self.i..]
    }

    fn ws(&mut self) {
        while let Some(c) = self.rest().chars().next().filter(|c| c.is_whitespace()) {
            self.i += c.len_utf8();
        }
    }

    fn eat(&mut self, t: &str) -> bool {
        self.ws();
        if self.rest().starts_with(t) {
            self.i += t.len();
            true
        } else {
            false
        }
    }

    /// 关键字（后面不能紧跟标识符字符）。
    fn word(&mut self, w: &str) -> bool {
        self.ws();
        let r = self.rest();
        if r.starts_with(w) && !r[w.len()..].starts_with(|c: char| c.is_ascii_alphanumeric() || c == '_') {
            self.i += w.len();
            true
        } else {
            false
        }
    }

    fn expect(&mut self, t: &str) -> Result<()> {
        ensure!(self.eat(t), "{}", trf!("这里应为“{t}”：{}", "expected \"{t}\" here: {}", self.rest()));
        Ok(())
    }

    /// 行首：赋值 / 自增可以不加括号。
    fn root(&mut self) -> Result<Expr> {
        for (op, pre) in [(0x16, "++"), (0x17, "--")] {
            if self.eat(pre) {
                let a = self.arg()?;
                return Ok(Expr { op, args: vec![a], stack: Vec::new() });
            }
        }
        let a = self.arg()?;
        self.ws();
        for (op, sym) in [(0x18, "++"), (0x19, "--")] {
            if self.eat(sym) {
                return Ok(Expr { op, args: vec![a], stack: Vec::new() });
            }
        }
        for &(op, sym) in &ASSIGN_BY_LEN {
            if self.rest().starts_with(sym) && !self.rest().starts_with("==") {
                self.i += sym.len();
                let b = self.arg()?;
                return Ok(Expr { op, args: vec![a, b], stack: Vec::new() });
            }
        }
        value_of(a)
    }

    /// 一个值：括号 / 调用形式，单个操作数（= push），或弹栈操作数的写法（= push 它，如 `sf32*{…}`、`l12`）。
    fn expr(&mut self) -> Result<Expr> {
        let a = self.arg()?;
        value_of(a)
    }

    /// 操作数位置：局部变量、原写法的操作数（含存储区变量名）、花括号子表达式，或括号 / 调用形式。
    fn arg(&mut self) -> Result<Arg> {
        self.ws();
        // 局部变量 l28 / l28:i32。
        if let Some(rest) = self.rest().strip_prefix('l')
            && let len = rest.bytes().take_while(u8::is_ascii_digit).count()
            && len > 0
            && !rest[len..].starts_with(|c: char| c.is_ascii_alphanumeric() || c == '_')
        {
            let off: u32 = rest[..len].parse().context(tr!("局部变量偏移太大", "local offset too large"))?;
            self.i += 1 + len;
            let t = if self.rest().starts_with(':') && self.rest()[1..].starts_with(|c: char| c.is_ascii_alphabetic()) {
                self.i += 1;
                let name = self.word_token();
                parse_type(&name).with_context(|| trf!("未知类型“{name}”", "unknown type \"{name}\""))?
            } else {
                *self.ctx.locals.get(&off).with_context(|| trf!("局部变量 l{off} 没有在 .locals 里声明类型", "local l{off} has no type declared in .locals"))?
            };
            let kid = Expr { op: LOCAL, args: vec![Arg::Tok(uint(off))], stack: Vec::new() };
            return Ok(Arg::Pop { ty: Some(t), deref: true, payload: Some(off), kid: Box::new(kid), local: true, braced: false });
        }
        // 类型前缀 + 花括号：`i32{E}`、`i32*{E}`、`*{E}`、`{E}`。
        let save = self.i;
        let ty_len = self.rest().find(|c: char| !(c.is_ascii_alphanumeric() || c == '.' || c == '_')).unwrap_or(self.rest().len());
        let after = &self.rest()[ty_len..];
        if after.starts_with('{') || after.starts_with("*{") {
            let name = self.rest()[..ty_len].to_owned();
            let ty = if name.is_empty() { None } else { Some(parse_type(&name).with_context(|| trf!("未知类型“{name}”", "unknown type \"{name}\""))?) };
            self.i += ty_len;
            let deref = self.eat("*");
            self.expect("{")?;
            let kid = self.expr()?;
            let payload = if self.eat(":") { Some(super::syntax::int(&self.number()?)?) } else { None };
            self.expect("}")?;
            return Ok(Arg::Pop { ty, deref, payload, kid: Box::new(kid), local: false, braced: true });
        }
        // 括号 / 调用形式：u32 弹栈、默认占位值。
        if self.compound_ahead() {
            let kid = self.compound()?;
            return Ok(Arg::Pop { ty: None, deref: false, payload: None, kid: Box::new(kid), local: false, braced: false });
        }
        self.i = save;
        let mut tok = self.operand_token()?;
        // 存储区变量可以带 `:类型`。
        if parse_global(&tok).is_some() && self.rest().starts_with(':') && self.rest()[1..].starts_with(|c: char| c.is_ascii_alphabetic()) {
            self.i += 1;
            tok = format!("{tok}:{}", self.word_token());
        }
        Ok(Arg::Tok(tok))
    }

    /// 类型名之类的词（字母、数字、`.`、`_`）。
    fn word_token(&mut self) -> String {
        let r = self.rest();
        let end = r.find(|c: char| !(c.is_ascii_alphanumeric() || c == '.' || c == '_')).unwrap_or(r.len());
        let w = r[..end].to_owned();
        self.i += end;
        w
    }

    /// 前面是括号、`&l` 或 `名字(` / `@标签(` 形式（名字不是操作数类型，如 `i32(5)`）。
    fn compound_ahead(&self) -> bool {
        let r = self.rest();
        if r.starts_with('(') || r.starts_with("&l") {
            return true;
        }
        let start = usize::from(r.starts_with('@'));
        let end = r[start..].find(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '.')).map_or(r.len(), |e| e + start);
        if end == start || !r[end..].starts_with('(') {
            return false;
        }
        let name = &r[start..end];
        start == 1 || name.starts_with("native") || OPS.iter().any(|(n, _)| *n == name)
    }

    /// `(a op b)`、`(a = b)`、`(++a)`、`&lN`、`名字(…)`、`@fn(…)`、`nativeN(…)`。
    fn compound(&mut self) -> Result<Expr> {
        self.ws();
        if self.eat("(") {
            let e = self.in_parens()?;
            self.expect(")")?;
            return Ok(e);
        }
        if self.eat("&l") {
            let off = self.number()?;
            ensure!(off.bytes().all(|b| b.is_ascii_digit()), "{}", trf!("&l 后面应为数字：{off}", "&l must be followed by a number: {off}"));
            return Ok(Expr { op: LOCAL, args: vec![Arg::Tok(off)], stack: Vec::new() });
        }
        let r = self.rest();
        let end = r.find('(').context(tr!("应为调用形式", "expected a call form"))?;
        let name = r[..end].to_owned();
        self.i += end + 1;
        let mut items = Vec::new();
        self.ws();
        if !self.eat(")") {
            loop {
                items.push(self.arg()?);
                if self.eat(")") {
                    break;
                }
                self.expect(",")?;
            }
        }
        let call = |op: u8, first: String, items: Vec<Arg>| -> Result<Expr> {
            let stack = items.into_iter().map(value_of).collect::<Result<Vec<_>>>()?;
            let n = stack.len() * 4;
            Ok(Expr { op, args: vec![Arg::Tok(first), Arg::Tok(n.to_string())], stack })
        };
        if let Some(label) = name.strip_prefix('@') {
            return call(CALL, format!("@{label}"), items);
        }
        if let Some(id) = name.strip_prefix("native").filter(|id| !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit())) {
            return call(NATIVE, id.to_owned(), items);
        }
        let op = OPS.iter().position(|(n, _)| !n.is_empty() && *n == name).with_context(|| trf!("未知指令 {name}", "unknown instruction {name}"))?;
        ensure!(
            items.len() == OPS[op].1,
            "{}",
            tr!(format!("{name} 需要 {} 个操作数", OPS[op].1), format!("{name} takes {} {}", OPS[op].1, vnab_core::log::noun(OPS[op].1, "operands")))
        );
        Ok(Expr { op: op as u8, args: items, stack: Vec::new() })
    }

    /// 括号里：二元运算、赋值、自增减。
    fn in_parens(&mut self) -> Result<Expr> {
        for (op, pre) in [(0x16, "++"), (0x17, "--")] {
            if self.eat(pre) {
                let a = self.arg()?;
                return Ok(Expr { op, args: vec![a], stack: Vec::new() });
            }
        }
        let a = self.arg()?;
        self.ws();
        for (op, sym) in [(0x18, "++"), (0x19, "--")] {
            if self.rest().starts_with(sym) && self.rest()[2..].trim_start().starts_with(')') {
                self.i += 2;
                return Ok(Expr { op, args: vec![a], stack: Vec::new() });
            }
        }
        for &(op, sym) in &IN_PARENS_OPS {
            if self.rest().starts_with(sym) {
                self.i += sym.len();
                let b = self.arg()?;
                return Ok(Expr { op, args: vec![a, b], stack: Vec::new() });
            }
        }
        bail!("{}", trf!("括号里应为运算：{}", "expected an operation in parentheses: {}", self.rest()))
    }

    fn number(&mut self) -> Result<String> {
        self.ws();
        let r = self.rest();
        let end = r.find(|c: char| !(c.is_ascii_alphanumeric() || c == '-')).unwrap_or(r.len());
        ensure!(end > 0, "{}", tr!("应为数字", "expected a number"));
        let n = r[..end].to_owned();
        self.i += end;
        Ok(n)
    }

    /// 原写法的一个操作数：到空白、逗号、右括号 / 花括号、运算符为止；引号、方括号、圆括号内的不算。
    fn operand_token(&mut self) -> Result<String> {
        self.ws();
        let r = self.rest();
        let (mut depth, mut quoted, mut escaped) = (0i32, false, false);
        let mut end = r.len();
        for (i, c) in r.char_indices() {
            if quoted {
                match c {
                    _ if escaped => escaped = false,
                    '\\' => escaped = true,
                    '"' => quoted = false,
                    _ => {}
                }
                continue;
            }
            match c {
                '"' => quoted = true,
                '(' | '[' => depth += 1,
                ')' | ']' if depth > 0 => depth -= 1,
                c if depth == 0
                    && (c.is_whitespace()
                        || matches!(c, ',' | ')' | '}' | ':' | '+' | '=' | '<' | '>' | '!' | '&' | '|' | '^' | '*' | '/' | '%')
                        || (c == '-' && i > 0)) =>
                {
                    end = i;
                    break;
                }
                _ => {}
            }
        }
        ensure!(end > 0, "{}", trf!("这里应为操作数：{}", "expected an operand here: {}", r));
        let tok = r[..end].to_owned();
        self.i += end;
        Ok(tok)
    }
}

/// 调用的参数：单个操作数 = push，局部变量 / 花括号写法不能直接当参数（那是弹栈操作数），复合形式就是它本身。
fn value_of(a: Arg) -> Result<Expr> {
    match a {
        Arg::Tok(t) => Ok(Expr { op: PUSH, args: vec![Arg::Tok(t)], stack: Vec::new() }),
        Arg::Pop { braced: false, local: false, kid, .. } => Ok(*kid),
        // `push_addr(l12:k6)` 这类写在参数位置时是“push 这个弹栈操作数”的简写不存在：保持一条 push。
        a @ Arg::Pop { .. } => Ok(Expr { op: PUSH, args: vec![a], stack: Vec::new() }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn raw(op: u8, args: &[(u8, u32)], toks: &[&str]) -> Raw {
        Raw { op, toks: toks.iter().map(|s| (*s).to_owned()).collect(), args: args.iter().map(|&(flag, value)| Operand { flag, value }).collect() }
    }

    fn texts(lines: &[Line]) -> Vec<String> {
        lines.iter().filter_map(|l| l.text.clone().map(|t| if !l.reset && l.stmt { format!("{t} stack=keep") } else { t })).collect()
    }

    #[test]
    fn folds_and_parses_back() {
        let mut ctx = Ctx::default();
        ctx.globals.insert(0, 0x23);
        ctx.globals.insert(4, 0x03);
        ctx.locals.insert(12, 0x24);
        let seg = vec![
            raw(0x2B, &[(3, 68), (3, 0)], &["68", "0"]),
            raw(0x15, &[(0x33, 0), (0x63, 0)], &["g0", "i32(pop)"]),
            raw(RESET, &[], &[]),
            raw(0x15, &[(0x13, 4), (3, 0)], &["g4", "0"]),
            raw(RESET, &[], &[]),
            raw(0x3D, &[(3, 12)], &["12"]),
            raw(0x2E, &[(0x56, 0xC)], &["k6[pop:0xC]"]),
            raw(0x2B, &[(3, 71), (3, 4)], &["71", "4"]),
            raw(JZ, &[(3, 99)], &["@L2"]),
            raw(PUSH, &[(3, 1)], &["1"]),
            raw(PUSH, &[(3, 2)], &["2"]),
            raw(0x02, &[(0x63, 0), (0x63, 0)], &["i32(pop)", "i32(pop)"]),
            raw(0x3D, &[(3, 12)], &["12"]),
            raw(0x15, &[(0x74, 12), (0x04, 1.0f32.to_bits())], &["sf32[pop:0xC]", "1.0"]),
        ];
        let lines = fold(&seg, &|_| false, &ctx);
        assert_eq!(
            texts(&lines),
            ["g0 = native68()", "g4 = 0", "if not native71(push_addr(l12:k6)) goto @L2", "(i32{2} - i32{1}) stack=keep", "l12 = 1.0 stack=keep"]
        );
        assert_eq!(lines.iter().map(|l| l.count + usize::from(l.reset)).sum::<usize>(), seg.len());
    }

    #[test]
    fn parse_forms() {
        let ctx = Ctx { globals: HashMap::from([(4, 0x03)]), ..Default::default() };
        let p = |s: &str| parse_statement(s, &ctx).unwrap().0;
        assert_eq!(p("goto @L3"), vec![(JUMP, vec!["@L3".to_owned()])]);
        assert_eq!(p("push \"a b, c\""), vec![(PUSH, vec!["\"a b, c\"".to_owned()])]);
        assert_eq!(p("@fn_01FE(&l12, 3)").len(), 3);
        assert_eq!(p("g4 <<= 2"), vec![(0x21, vec!["g4".to_owned(), "2".to_owned()])]);
        assert_eq!(p("g4:i32++"), vec![(0x18, vec!["g4:i32".to_owned()])]);
        assert!(parse_statement("(1 +", &ctx).is_err());
        assert!(parse_statement("l8 = 1", &ctx).is_err(), "未声明的局部变量");
        assert_eq!(ctx.resolve("x9C:sf32").unwrap(), Some(Operand { flag: 0x34, value: 0x8000_009C }));
        assert_eq!(global_name(0x8000_009C), "x9C");
    }
}
