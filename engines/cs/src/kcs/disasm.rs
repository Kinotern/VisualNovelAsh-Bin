//! KCS → 反汇编文本。
//!
//! 标签由字节码推出：`entry` 是入口，`fn_偏移` 是 call 的目标，`L编号` 是其他跳转目标。
//! 直接值等于某个字符串的 VM 地址时写成 `"文字"@地址`：值就是写着的地址，文字只是说明（回编时核对这个地址的字符串还是它）。
//! 一个数恰好等于地址也不会被改掉。解不出的字节码报错（见 [`super::decode_all`]）。

use std::collections::{BTreeMap, HashMap};
use std::fmt::Write as _;

use anyhow::Result;

use super::syntax::{operand, quote, type_name, uint};
use super::{Insn, Operand, Script, branch_arg, decode_all, expr, natives, op_info};
use crate::text::{self, Codepage};

/// 操作数的名字（只给不看名字难懂的那些；跳转目标写 `@标签` 已经够清楚）。
pub fn role(op: u8, index: usize) -> Option<&'static str> {
    Some(match (op, index) {
        // return：第一个是返回值字节数，第二个是参数字节数（等于调用方 call 的 args）。
        (0x2A, 1) | (0x2B, 1) | (0x2C, 1) => "args",
        (0x2B, 0) => "id",
        (0x2C, 0) => "ret",
        (0x30, 1) | (0x31 | 0x32, 0) => "bytes",
        (0x34, 0) => "key",
        (0x35, 0) => "min",
        (0x35, 1) => "max",
        (0x41, 0) => "line",
        (0x41, 1) => "source",
        (0x43, 0) => "first",
        (0x43, 1) | (0x44, 0) => "count",
        _ => return None,
    })
}

/// 会标出字符串的操作数：push 的值、store 的源、debug_line 的源文件名（只影响写法，值不变）。
fn may_be_string(op: u8, index: usize) -> bool {
    matches!((op, index), (0x25, 0) | (0x15, 1) | (0x41, 1))
}

/// 一个函数返回几个字节：从入口沿控制流走到的全部 return 一致时是它，不一致、走不清楚（跳转目标不是直接值等）是 None。
fn return_bytes(insns: &[Insn], entry: usize) -> Option<u32> {
    let at = |offset: usize| insns.binary_search_by_key(&offset, |i| i.offset).ok();
    let mut seen = std::collections::HashSet::new();
    let mut todo = vec![at(entry)?];
    let mut found: Option<u32> = None;
    while let Some(k) = todo.pop() {
        if !seen.insert(k) {
            continue;
        }
        let i = insns.get(k)?;
        let target = || branch_arg(i.op).and_then(|b| i.args[b].is_direct().then_some(i.args[b].value as usize)).and_then(at);
        match i.op {
            0x2C => {
                let n = i.args[0].is_direct().then_some(i.args[0].value)?;
                if *found.get_or_insert(n) != n {
                    return None;
                }
            }
            0x3B => {}
            0x29 => todo.push(target()?),
            0x27 | 0x28 | 0x34 | 0x35 => {
                todo.push(target()?);
                todo.push(k + 1);
            }
            _ => todo.push(k + 1),
        }
    }
    found
}

pub fn disasm(s: &Script, cp: Codepage, name: &str, table: Option<natives::Table>) -> Result<String> {
    let insns = decode_all(&s.code)?;
    let mut starts: Vec<usize> = insns.iter().map(|i| i.offset).collect();
    starts.push(s.code.len());
    // 标签：入口、call 目标、其他跳转目标（必须落在指令边界上）。
    let mut labels: BTreeMap<usize, String> = BTreeMap::new();
    if !s.code.is_empty() {
        labels.insert(0, "entry".into());
    }
    let mut others = Vec::new();
    for i in &insns {
        let Some(k) = branch_arg(i.op) else { continue };
        let a = i.args[k];
        let t = a.value as usize;
        if !a.is_direct() || starts.binary_search(&t).is_err() {
            continue;
        }
        if i.op == 0x2A {
            labels.entry(t).or_insert_with(|| format!("fn_{t:04X}"));
        } else {
            others.push(t);
        }
    }
    others.sort_unstable();
    others.dedup();
    let mut n = 0;
    for t in others {
        labels.entry(t).or_insert_with(|| {
            n += 1;
            format!("L{n}")
        });
    }
    let shown: Vec<String> = s.strings.iter().map(|x| text::decode(&x.bytes, cp)).collect();
    let by_addr: HashMap<u32, &str> = s.strings.iter().zip(&shown).map(|(x, t)| (x.address, t.as_str())).collect();

    // 存储区变量（不弹栈的取内存操作数）：每个地址取最常用的类型声明在文件头，用法不同的在名字后注明。
    let mut ctx = expr::Ctx::default();
    let mut votes: BTreeMap<u32, BTreeMap<u8, usize>> = BTreeMap::new();
    for i in &insns {
        for a in i.args.iter().filter(|a| a.flag & (Operand::MEM | Operand::POP) == Operand::MEM) {
            *votes.entry(a.value).or_default().entry(a.flag & !Operand::MEM).or_default() += 1;
        }
    }
    for (addr, v) in &votes {
        ctx.globals.insert(*addr, majority(v));
    }

    let mut out = String::new();
    let title = if name.is_empty() { String::new() } else { trf!("：{name}", ": {name}") };
    let _ = writeln!(out, ";! {}{title}", tr!("vnab 反汇编", "vnab disassembly"));
    let _ = writeln!(
        out,
        ";! {}",
        tr!(
            "栈指令折成表达式；语句后默认清栈（reset_stack），不清的写 stack=keep。改完能原样编回去。native 的作用名是 2.6.1.90 的记录，没有逐个核对过这个游戏的 exe",
            "stack code is folded into expressions; a statement is followed by reset_stack unless it says stack=keep. Assembles back exactly. Purpose names of natives come from a 2.6.1.90 record and were not checked against this game's exe"
        )
    );
    let h = &s.header;
    let _ = write!(out, ".kcs version={}.{} storage=0x{:X} stack=0x{:X}", h.version & 0xFFFF, h.version >> 16, h.storage, h.stack);
    if h.unknown_2c != 0 {
        let _ = write!(out, " unknown_2c=0x{:X}", h.unknown_2c);
    }
    let _ = write!(out, " capacity=0x{:X}", h.capacity);
    let _ = write!(out, " encoding={}", cp.name());
    out.push('\n');
    if !ctx.globals.is_empty() {
        let _ = writeln!(
            out,
            ";! {}",
            tr!(
                "存储区变量的类型：g = 存储区地址，x = 外部共享区（地址最高位为 1）",
                "types of storage variables: g = storage address, x = external shared area (address with the top bit set)"
            )
        );
        for line in declare(".var", ctx.globals.iter().map(|(&a, &t)| (expr::global_name(a), a, t))) {
            let _ = writeln!(out, "{line}");
        }
    }

    let label_line = |out: &mut String, at: usize| {
        if let Some(l) = labels.get(&at) {
            if l.starts_with("fn_") {
                out.push('\n');
            }
            let _ = writeln!(out, "{l}:");
        }
    };
    // 每条指令的原写法（操作数不带名字，存储区操作数写变量名）与注释。
    let mut raws = Vec::with_capacity(insns.len());
    let mut notes = Vec::with_capacity(insns.len());
    for i in &insns {
        let mut note = None;
        let toks = i
            .args
            .iter()
            .enumerate()
            .map(|(k, &a)| {
                if a.flag & (Operand::MEM | Operand::POP) == Operand::MEM {
                    return ctx.global_token(a);
                }
                let direct = if branch_arg(i.op) == Some(k) && a.is_direct() {
                    let l = labels.get(&(a.value as usize)).map(|l| format!("@{l}"));
                    if l.is_none() {
                        note = Some(tr!(
                            "跳转目标不在指令边界上：这个脚本不能插删指令",
                            "jump target is not on an instruction boundary: instructions cannot be inserted or removed in this script"
                        ));
                    }
                    l
                } else if may_be_string(i.op, k) && a.flag == Operand::IMM {
                    by_addr.get(&a.value).map(|t| format!("{}@{}", quote(t), uint(a.value)))
                } else {
                    None
                };
                operand(a, direct)
            })
            .collect();
        raws.push(expr::Raw { op: i.op, toks, args: i.args.clone() });
        notes.push(note);
    }
    // call 的目标函数有没有返回值（沿控制流看它的全部 return，按入口地址记忆化；看不清楚的不折）。
    let ret_cache: std::cell::RefCell<HashMap<usize, Option<u32>>> = std::cell::RefCell::new(HashMap::new());
    let call_pushes = |r: &expr::Raw| {
        if !r.args[0].is_direct() {
            return false;
        }
        let entry = r.args[0].value as usize;
        let ret = *ret_cache.borrow_mut().entry(entry).or_insert_with(|| return_bytes(&insns, entry));
        ret.is_some_and(|n| n != 0)
    };
    // native 的作用名（行尾注释）。
    let native_note = |range: std::ops::Range<usize>| -> Result<Option<String>> {
        let Some(table) = table else { return Ok(None) };
        let mut names: Vec<String> = Vec::new();
        for r in raws[range].iter().filter(|r| r.op == 0x2B && r.args.iter().all(|a| a.flag == Operand::IMM)) {
            let id = r.args[0].value;
            names.push(match natives::label(table, id, &[r.args[1].value])? {
                natives::Label::Name(n) => format!("{id} {n}"),
                natives::Label::Unchecked(n) => trf!("{id} {n}（没核对参数）", "{id} {n} (arguments unchecked)"),
                natives::Label::Differs { name, .. } => trf!("{id} {name}（参数与记录不同）", "{id} {name} (arguments differ from the record)"),
                natives::Label::Unknown => format!("{id} ?"),
            });
        }
        Ok((!names.is_empty()).then(|| names.join(tr!("，", ", "))))
    };
    let raw_line = |out: &mut String, k: usize, extra: Option<String>| {
        let Some((name, _)) = op_info(raws[k].op) else { return };
        let _ = write!(out, "    {name}");
        for (j, t) in raws[k].toks.iter().enumerate() {
            out.push(' ');
            if let Some(r) = role(raws[k].op, j) {
                out.push_str(r);
                out.push('=');
            }
            out.push_str(t);
        }
        let notes: Vec<String> = notes[k].map(str::to_owned).into_iter().chain(extra).collect();
        if !notes.is_empty() {
            let _ = write!(out, "  ; {}", notes.join(tr!("；", "; ")));
        }
        out.push('\n');
    };
    // 段：在标签处断开（跳转可能从别处进来，栈上的值不能跨段折）；带注释的指令单独一段。函数从 entry / fn_ 标签开始。
    let mut segments: Vec<(usize, usize)> = Vec::new();
    let mut i = 0;
    while i < insns.len() {
        let mut j = i + 1;
        if notes[i].is_none() {
            while j < insns.len() && !labels.contains_key(&insns[j].offset) && notes[j].is_none() {
                j += 1;
            }
        }
        segments.push((i, j));
        i = j;
    }
    let is_fn = |k: usize| labels.get(&insns[k].offset).is_some_and(|l| l == "entry" || l.starts_with("fn_"));
    let mut si = 0;
    while si < segments.len() {
        // 一个函数的各段：到下一个 entry / fn_ 标签为止。
        let mut sj = si + 1;
        while sj < segments.len() && !is_fn(segments[sj].0) {
            sj += 1;
        }
        // 第一遍：仅沿表达式树统计局部变量的类型票数，不生成文本也不做回编核对。
        let mut seen: HashMap<u32, HashMap<u8, usize>> = HashMap::new();
        for &(a, b) in &segments[si..sj] {
            expr::collect_locals(&raws[a..b], &call_pushes, &mut seen);
        }
        ctx.locals = seen.iter().map(|(&off, v)| (off, majority(v))).collect();
        for (n, &(a, b)) in segments[si..sj].iter().enumerate() {
            label_line(&mut out, insns[a].offset);
            if n == 0 && !ctx.locals.is_empty() {
                for line in declare("    .locals", ctx.locals.iter().map(|(&o, &t)| (format!("l{o}"), o, t))) {
                    let _ = writeln!(out, "{line}");
                }
            }
            let mut k = a;
            for line in expr::fold(&raws[a..b], &call_pushes, &ctx) {
                let note = native_note(k..k + line.count)?;
                match &line.text {
                    Some(t) => {
                        let keep = if line.stmt && !line.reset { " stack=keep" } else { "" };
                        let _ = write!(out, "    {t}{keep}");
                        if let Some(n) = note {
                            let _ = write!(out, "  ; {n}");
                        }
                        out.push('\n');
                    }
                    None => raw_line(&mut out, k, note),
                }
                // 不是表达式语句的行（跳转、原写法）后面的 reset_stack 单独一行。
                if line.reset && !line.stmt {
                    let _ = writeln!(out, "    reset_stack");
                }
                k += line.count + usize::from(line.reset);
            }
        }
        si = sj;
    }
    label_line(&mut out, s.code.len());

    if !s.strings.is_empty() {
        let _ = writeln!(
            out,
            "\n;! {}",
            tr!(
                "字符串：VM 地址 + 内容。指令里的 \"文字\"@地址 只是这个地址；要换成新字符串就写 \"新文字\"（不带 @），地址自动分配",
                "strings: VM address + text. \"text\"@address in an instruction is just that address; write \"new text\" (without @) to use a new string with an automatic address"
            )
        );
        for (x, t) in s.strings.iter().zip(&shown) {
            let _ = writeln!(out, ".string {} {}", uint(x.address), quote(t));
        }
    }
    Ok(out)
}

/// 票数最多的类型（并列取标志值小的，结果稳定）：只决定 `.var` / `.locals` 怎么声明，用法不同的逐个写明类型，回编不受影响。
fn majority<'a>(v: impl IntoIterator<Item = (&'a u8, &'a usize)>) -> u8 {
    v.into_iter().max_by_key(|&(&t, &n)| (n, std::cmp::Reverse(t))).map_or(Operand::IMM, |(&t, _)| t)
}

/// 类型声明行：同类型的放一行（`.var u32 g4 g8`），按名字对应的地址 / 偏移排序；名字多时分行。
fn declare(head: &str, items: impl Iterator<Item = (String, u32, u8)>) -> Vec<String> {
    let mut by_type: BTreeMap<String, Vec<(u32, String)>> = BTreeMap::new();
    for (name, key, t) in items {
        by_type.entry(type_name(t)).or_default().push((key, name));
    }
    let mut out = Vec::new();
    for (t, mut names) in by_type {
        names.sort();
        for chunk in names.chunks(16) {
            let list: Vec<&str> = chunk.iter().map(|(_, n)| n.as_str()).collect();
            out.push(format!("{head} {t} {}", list.join(" ")));
        }
    }
    out
}
