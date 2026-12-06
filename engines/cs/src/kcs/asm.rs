//! 反汇编文本 → KCS。两遍：第一遍按指令长度（1 + 5 × 操作数个数）算出标签偏移，第二遍编码操作数。
//!
//! 字符串：`.string 地址 "文字"` 固定地址；`.string "文字"` 和指令里的 `"文字"`（不带 `@`，已有相同内容的就用它的地址）在已有字符串之后
//! 依次分配地址（每个占 长度 + 2 字节），存储区大小随之增大。地址区间重叠会报错。指令里的 `"文字"@地址` 就是这个地址，
//! 那里的字符串不是这段文字时报错。`.kcs` 行的各项都要写。

use std::collections::HashMap;

use anyhow::{Context, Result, bail, ensure};

use super::disasm::role;
use super::syntax::{int, parse_operand, tokens, unquote};
use super::{OPS, Operand, Script, Str, branch_arg, decode};
use crate::text::{self, Codepage};

/// 一条指令：opcode 和各操作数的写法。
struct Item {
    op: u8,
    args: Vec<String>,
}

pub fn asm(s: &mut Script, src: &str) -> Result<()> {
    let mut header: Vec<String> = Vec::new();
    let mut string_lines = Vec::new();
    let mut items = Vec::new();
    let mut labels: HashMap<String, usize> = HashMap::new();
    let mut at = 0usize;
    // 变量声明：.var（全局，整个文件）与 .locals（当前函数，到下一条 .locals 为止）。
    let mut ctx = super::expr::Ctx::default();
    // 连续几行 .locals 是同一份声明（名字多时分行）；隔了别的行再出现就是新函数的声明。
    let mut prev_locals = false;
    for (no, line) in src.lines().enumerate() {
        let where_ = || trf!("第 {} 行：{}", "line {}: {}", no + 1, line.trim());
        let (body, keep) = split_line(line);
        let toks = tokens(body).with_context(|| trf!("第 {} 行", "line {}", no + 1))?;
        let Some(&first) = toks.first() else { continue };
        let is_locals = first == ".locals";
        let push = |op: u8, args: Vec<String>, at: &mut usize, items: &mut Vec<(usize, Item)>| {
            *at += 1 + 5 * OPS[usize::from(op)].1;
            items.push((no, Item { op, args }));
        };
        match first {
            ".kcs" => header.extend(toks[1..].iter().map(|t| (*t).to_owned())),
            ".string" => string_lines.push((no, toks.iter().map(|t| (*t).to_owned()).collect::<Vec<_>>())),
            ".var" => declare(&toks[1..], &mut ctx.globals, true).with_context(where_)?,
            ".locals" => {
                if !prev_locals {
                    ctx.locals.clear();
                }
                declare(&toks[1..], &mut ctx.locals, false).with_context(where_)?;
            }
            _ if toks.len() == 1 && first.ends_with(':') => {
                let name = &first[..first.len() - 1];
                ensure!(labels.insert(name.to_owned(), at).is_none(), "{}: {}", where_(), trf!("标签 {name} 重复", "duplicate label {name}"));
            }
            // 一行一条的原写法：助记符 + 正好那么多个操作数。
            // （操作数都得是原写法：`push l16` 这种带局部变量、花括号的按表达式写法解析。）
            name if OPS.iter().any(|(n, k)| !n.is_empty() && *n == name && *k == toks.len() - 1)
                && toks[1..].iter().enumerate().all(|(k, t)| raw_operand(&ctx, name, k, t)) =>
            {
                ensure!(!keep, "{}: {}", where_(), tr!("stack=keep 只用于表达式语句", "stack=keep only applies to expression statements"));
                let op = OPS.iter().position(|(n, _)| *n == name).context("op")? as u8;
                push(op, toks[1..].iter().map(|t| (*t).to_owned()).collect(), &mut at, &mut items);
            }
            // 表达式写法：表达式语句后面默认跟 reset_stack，写了 stack=keep 的不跟。
            _ => {
                let (insns, stmt) = super::expr::parse_statement(body, &ctx).with_context(where_)?;
                ensure!(!keep || stmt, "{}: {}", where_(), tr!("stack=keep 只用于表达式语句", "stack=keep only applies to expression statements"));
                for (op, args) in insns {
                    push(op, args, &mut at, &mut items);
                }
                if stmt && !keep {
                    push(super::expr::RESET, Vec::new(), &mut at, &mut items);
                }
            }
        }
        prev_locals = is_locals;
    }

    // 文件头：version、storage、stack、capacity、encoding 必填（不照原文件补）；unknown_2c 是 0 时反汇编不写，没写就是 0。
    let mut cp = None;
    let mut seen: Vec<String> = Vec::new();
    s.header.unknown_2c = 0;
    for kv in header {
        let (k, v) = kv.split_once('=').with_context(|| trf!(".kcs 的参数要写成 键=值：{kv}", ".kcs parameters are key=value: {kv}"))?;
        let h = &mut s.header;
        ensure!(!seen.iter().any(|x| x == k), "{}", trf!(".kcs 的 {k}= 写了两次", ".kcs gives {k}= twice"));
        seen.push(k.to_owned());
        match k {
            "version" => h.version = version(v)?,
            "storage" => h.storage = int(v)?,
            "stack" => h.stack = int(v)?,
            "unknown_2c" => h.unknown_2c = int(v)?,
            "capacity" => h.capacity = int(v)?,
            "encoding" => cp = Some(Codepage::parse(v)?),
            _ => bail!("{}", trf!(".kcs 未知参数 {k}", "unknown .kcs parameter {k}")),
        }
    }
    for k in ["version", "storage", "stack", "capacity", "encoding"] {
        ensure!(seen.iter().any(|x| x == k), "{}", trf!(".kcs 行缺少 {k}=（重新反汇编）", "the .kcs line has no {k}= (disassemble again)"));
    }
    let cp = cp.context(tr!(".kcs 行缺少 encoding=（重新反汇编）", "the .kcs line has no encoding= (disassemble again)"))?;

    // 字符串表：先放固定地址的，再给其余的分配地址。
    let mut strings = Strings::new(s.header.storage, cp);
    let mut auto = Vec::new();
    for (no, toks) in string_lines {
        let where_ = || trf!("第 {} 行", "line {}", no + 1);
        let (addr, lit) = match &toks[1..] {
            [lit] => (None, lit.as_str()),
            [addr, lit] => (Some(int(addr).with_context(where_)?), lit.as_str()),
            _ => bail!("{}: {}", where_(), tr!(".string 的写法是 .string [地址] \"文字\"", ".string is written .string [address] \"text\"")),
        };
        let bytes = text::to_bytes(&unquote(lit).with_context(where_)?, cp).with_context(where_)?;
        match addr {
            Some(address) => strings.push_fixed(address, bytes),
            None => auto.push(bytes),
        }
    }
    strings.next = strings.list.iter().map(|x| x.address.saturating_add(x.bytes.len() as u32 + 2)).fold(strings.next, u32::max);
    for bytes in auto {
        strings.add(bytes)?;
    }

    // 第二遍：编码
    let mut code = Vec::with_capacity(at);
    // 目标写成数字（不是标签）的跳转：插删指令时不会跟着移动。
    let mut fixed_jump: Option<usize> = None;
    for (no, Item { op, args }) in items {
        let where_ = || trf!("第 {} 行", "line {}", no + 1);
        code.push(op);
        for (k, tok) in args.into_iter().enumerate() {
            let tok = strip_role(op, k, &tok).with_context(where_)?;
            let mut direct = |t: &str| -> Result<u32> {
                if let Some(name) = t.strip_prefix('@') {
                    let at = labels.get(name).with_context(|| trf!("标签 {name} 不存在", "label {name} does not exist"))?;
                    return u32::try_from(*at).context(tr!("代码超过 4 GiB", "code exceeds 4 GiB"));
                }
                match t.rsplit_once("\"@") {
                    Some((lit, addr)) => strings.at(int(addr)?, &unquote(&format!("{lit}\""))?),
                    None => strings.address(&unquote(t)?),
                }
            };
            let o = match ctx.resolve(tok).with_context(where_)? {
                Some(o) => o,
                None => parse_operand(tok, &mut direct).with_context(|| trf!("第 {} 行：操作数“{tok}”", "line {}: operand \"{tok}\"", no + 1))?,
            };
            if branch_arg(op) == Some(k) && o.flag & (Operand::MEM | Operand::POP) == 0 && !tok.contains('@') {
                fixed_jump.get_or_insert(no + 1);
            }
            code.push(o.flag);
            code.extend(o.value.to_le_bytes());
        }
    }
    if let Some(line) = fixed_jump {
        let starts = |c: &[u8]| -> Vec<usize> { decode(c).0.iter().map(|i| i.offset).collect() };
        ensure!(
            starts(&code) == starts(&s.code),
            "{}",
            trf!(
                "第 {line} 行的跳转目标写的是数字，插删指令后会跳到别处；改成 @标签，或不要插删指令",
                "line {line} jumps to a number, which would be wrong after inserting or removing instructions; use an @label, or keep the instruction layout"
            )
        );
    }

    // 地址区间不能重叠（每个字符串占 长度 + 2 字节）。
    let mut spans: Vec<(u64, u64)> = strings.list.iter().map(|x| (u64::from(x.address), u64::from(x.address) + x.bytes.len() as u64 + 2)).collect();
    spans.sort_unstable();
    for w in spans.windows(2) {
        ensure!(
            w[0].1 <= w[1].0,
            "{}",
            trf!(
                "字符串地址 0x{:X} 与 0x{:X} 的区间重叠；改长的字符串请去掉地址（写 .string \"文字\"），让它重新分配",
                "string addresses 0x{:X} and 0x{:X} overlap; drop the address of a lengthened string (write .string \"text\") so it is reallocated",
                w[0].0,
                w[1].0
            )
        );
    }
    let end = spans.iter().map(|w| w.1).max().unwrap_or(0);
    s.header.storage = u32::try_from(end.max(u64::from(s.header.storage))).context(tr!("存储区超过 4 GiB", "storage exceeds 4 GiB"))?;
    s.code = code;
    s.strings = strings.list;
    // 解压缓冲要放得下代码和字符串区（引擎按这个字段分配）。
    let need = u32::try_from(s.code.len() + s.table()?.len()).context(tr!("代码过长", "code is too long"))?;
    s.header.capacity = s.header.capacity.max(need);
    Ok(())
}

/// `args=4` 这样带名字的操作数：去掉名字（名字必须和该位置的一致）。
fn strip_role(op: u8, k: usize, tok: &str) -> Result<&str> {
    let Some((name, rest)) = tok.split_once('=').filter(|(n, _)| !n.is_empty() && n.bytes().all(|b| b.is_ascii_lowercase() || b == b'_')) else {
        return Ok(tok);
    };
    match role(op, k) {
        Some(r) if r == name => Ok(rest),
        expected => {
            bail!("{}", trf!("第 {} 个操作数应为 {}，写的是 {name}=", "operand {} should be {}, but {name}= was written", k + 1, expected.unwrap_or("-")))
        }
    }
}

struct Strings {
    list: Vec<Str>,
    by_addr: HashMap<u32, usize>,
    by_bytes: HashMap<Vec<u8>, u32>,
    /// 下一个自动分配的地址。
    next: u32,
    cp: Codepage,
}

impl Strings {
    fn new(next: u32, cp: Codepage) -> Self {
        Self { list: Vec::new(), by_addr: HashMap::new(), by_bytes: HashMap::new(), next, cp }
    }

    fn push_fixed(&mut self, address: u32, bytes: Vec<u8>) {
        let idx = self.list.len();
        self.by_bytes.entry(bytes.clone()).or_insert(address);
        self.by_addr.entry(address).or_insert(idx);
        self.list.push(Str { address, bytes });
    }

    fn add(&mut self, bytes: Vec<u8>) -> Result<u32> {
        let address = self.next;
        self.next = u32::try_from(bytes.len() + 2).ok().and_then(|n| address.checked_add(n)).context(tr!("存储区超过 4 GiB", "storage exceeds 4 GiB"))?;
        let idx = self.list.len();
        self.by_bytes.entry(bytes.clone()).or_insert(address);
        self.by_addr.entry(address).or_insert(idx);
        self.list.push(Str { address, bytes });
        Ok(address)
    }

    /// `"文字"@地址`：那个地址上的字符串要正是这段文字。
    fn at(&self, address: u32, text: &str) -> Result<u32> {
        let bytes = text::to_bytes(text, self.cp)?;
        ensure!(
            self.by_addr.get(&address).is_some_and(|&idx| self.list[idx].bytes == bytes),
            "{}",
            trf!(
                "0x{address:X} 处的字符串不是“{text}”；要改 .string 的文字就两处一起改，要换成新字符串就去掉 @地址",
                "the string at 0x{address:X} is not \"{text}\"; change both places to edit the .string, or drop @address to use a new string"
            )
        );
        Ok(address)
    }

    /// 内容相同的第一个字符串的地址；没有就新增一个。
    fn address(&mut self, text: &str) -> Result<u32> {
        let bytes = text::to_bytes(text, self.cp)?;
        match self.by_bytes.get(&bytes) {
            Some(&addr) => Ok(addr),
            None => self.add(bytes),
        }
    }
}

/// 一行 → (去掉 `;` 注释后的内容, 行尾有没有 `stack=keep`)。引号里的 `;` 不算。
fn split_line(line: &str) -> (&str, bool) {
    let (mut quoted, mut escaped) = (false, false);
    let mut end = line.len();
    for (i, c) in line.char_indices() {
        if quoted {
            match c {
                _ if escaped => escaped = false,
                '\\' => escaped = true,
                '"' => quoted = false,
                _ => {}
            }
        } else if c == '"' {
            quoted = true;
        } else if c == ';' {
            end = i;
            break;
        }
    }
    let body = line[..end].trim_end();
    match body.strip_suffix("stack=keep") {
        Some(b) if b.ends_with(char::is_whitespace) => (b.trim_end(), true),
        _ => (body, false),
    }
}

/// `.var u32 g4 g8, i32 gC` / `.locals f32 l12 l16, u32 l40`：类型 + 名字，逗号分组。
fn declare(toks: &[&str], into: &mut HashMap<u32, u8>, global: bool) -> Result<()> {
    let joined = toks.join(" ");
    for group in joined.split(',').map(str::trim).filter(|g| !g.is_empty()) {
        let mut it = group.split_whitespace();
        let t = it.next().unwrap_or_default();
        let flag = super::syntax::parse_type(t).with_context(|| trf!("未知类型“{t}”", "unknown type \"{t}\""))?;
        for name in it {
            let key = if global {
                super::expr::parse_global(name).with_context(|| {
                    trf!("“{name}”不是变量名（g + 十六进制地址，或 x + 十六进制地址）", "\"{name}\" is not a variable name (g or x + hex address)")
                })?
            } else {
                name.strip_prefix('l')
                    .and_then(|n| n.parse().ok())
                    .with_context(|| trf!("“{name}”不是局部变量名（l + 偏移）", "\"{name}\" is not a local name (l + offset)"))?
            };
            into.insert(key, flag);
        }
    }
    Ok(())
}

/// `.kcs version=` 的值：`主.次`（低 16 位主版本、高 16 位次版本）或整数。
fn version(v: &str) -> Result<u32> {
    match v.split_once('.') {
        Some((major, minor)) => {
            let (a, b): (u32, u32) = (major.parse()?, minor.parse()?);
            ensure!(a <= 0xFFFF && b <= 0xFFFF, "{}", trf!("版本号 {v} 超出范围", "version {v} is out of range"));
            Ok(a | b << 16)
        }
        None => int(v),
    }
}

/// 这个词是不是原写法的操作数（含 `args=` 这类名字和存储区变量名）。
fn raw_operand(ctx: &super::expr::Ctx, name: &str, k: usize, tok: &str) -> bool {
    let Some(op) = OPS.iter().position(|(n, _)| *n == name) else { return false };
    let Ok(tok) = strip_role(op as u8, k, tok) else { return false };
    matches!(ctx.resolve(tok), Ok(Some(_))) || parse_operand(tok, &mut |_| Ok(0)).is_ok()
}
