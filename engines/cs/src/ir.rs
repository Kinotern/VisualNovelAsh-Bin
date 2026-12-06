//! CST 剧本与 KCS 脚本 → 共用脚本 IR（`vnab_core::ir`）。
//!
//! 反汇编文本格式不变（逐字节回编靠它）；这里另给一个无损的结构化视图：每条记录 / 指令一条 [`Instruction`]，
//! 保留字节区间（解码后资源里的偏移）、原生助记符、`namespace` / `code`，操作数按原顺序、原字节保留。
//! 语义映射对照引擎指令表。
//!
//! * “解码后资源”：CST 是解压后的正文（表头 16 字节 + 输入组 + 偏移表 + 文本池）；
//!   KCS 是文件头 0x34 字节 + 解压后的代码与字符串区（与文件头 0x28 的“解压后总长”一致）。

use anyhow::{Context, Result, ensure};
use vnab_core::ir::{
    Arg, ArgName, Attribute, BasicOperation as B, ControlFlowOperation as C, DataOperation, Instruction, Opcode, Operation, Qualifier as Q, RuntimeOperation,
    Script, Section, Span, StorageOperation as S, TextOperation, Token, VERSION, Value,
};

use crate::cst::{self, Record};
use crate::kcs::{self, Operand};

fn span(offset: usize, size: usize) -> Span {
    Span { offset: offset as u64, size: size as u64 }
}

fn section(name: &str, bytes: &[u8], from: usize, to: usize) -> Result<Section> {
    let raw = bytes.get(from..to).with_context(|| trf!("{name} 越界（0x{from:X}–0x{to:X}）", "{name} is out of range (0x{from:X}–0x{to:X})"))?;
    Ok(Section { name: name.to_owned(), span: span(from, to - from), raw: raw.to_vec() })
}

fn opcode(operation: Operation, variant: Option<Q>, namespace: &str, code: u8, mnemonic: &str) -> Opcode {
    Opcode { operation, variant, namespace: namespace.to_owned(), code: u32::from(code), native_mnemonic: (!mnemonic.is_empty()).then(|| mnemonic.to_owned()) }
}

fn arg(name: ArgName, native: Option<&str>, at: Span, value: Value, attributes: Vec<Attribute>) -> Arg {
    Arg { name, native_name: native.map(str::to_owned), span: at, value, attributes }
}

fn attr(name: &str, value: u64) -> Attribute {
    Attribute { name: name.to_owned(), value }
}

fn u32_at(b: &[u8], at: usize) -> Option<usize> {
    Some(u32::from_le_bytes(b.get(at..at + 4)?.try_into().ok()?) as usize)
}

// ---------------------------------------------------------------- CST

/// CST 记录 → IR 操作（全部是已核对的语义：等待输入、换页、正文、说话人、命令行、调试信息）。
fn cst_op(r: &Record) -> (Operation, Option<Q>, &'static str) {
    match r {
        Record::Input => (Operation::Text(TextOperation::Wait), None, "input"),
        Record::Page => (Operation::Text(TextOperation::Clear), None, "page"),
        Record::Message(_) => (Operation::Text(TextOperation::Show), None, "msg"),
        Record::Name(_) => (Operation::Text(TextOperation::Show), Some(Q::Speaker), "name"),
        Record::Command(_) => (Operation::Runtime(RuntimeOperation::EngineCall), None, "cmd"),
        Record::Debug { .. } => (Operation::Data(DataOperation::SourceLocation), None, "debug"),
        Record::Other { .. } => (Operation::Unknown, None, "raw"),
    }
}

impl cst::Scene {
    /// 无损转成 IR：每条记录一条指令（区间是文本池里的 `01 类型 文本 00`），文本按场景的编码无损解码
    /// （编码不能原样表示的字节是 `{\xHH}` 转义，与反汇编相同）。
    pub fn to_ir(&self) -> Result<Script> {
        let payload = self.payload()?;
        let groups = u32_at(&payload, 4).context("CST header")?;
        let offsets_at = 16 + u32_at(&payload, 8).context("CST header")?;
        let pool_at = 16 + u32_at(&payload, 12).context("CST header")?;
        ensure!(offsets_at <= pool_at && pool_at <= payload.len(), "CST layout");
        let sections = vec![
            section("header", &payload, 0, 16)?,
            section("input_groups", &payload, 16, 16 + groups * 8)?,
            section("record_offsets", &payload, offsets_at, pool_at)?,
            section("text_pool", &payload, pool_at, payload.len())?,
        ];
        let mut instructions = Vec::with_capacity(self.records.len());
        for (i, r) in self.records.iter().enumerate() {
            let at = pool_at + u32_at(&payload, offsets_at + i * 4).with_context(|| format!("CST record {i}"))?;
            let len = payload.get(at + 2..).and_then(|t| t.iter().position(|&b| b == 0)).with_context(|| format!("CST record {i}"))?;
            let (operation, variant, mnemonic) = cst_op(r);
            let text_span = span(at + 2, len);
            let text = Value::Text(r.text().to_owned());
            let args = match r {
                Record::Input | Record::Page => Vec::new(),
                Record::Message(_) | Record::Name(_) => vec![arg(ArgName::Text, None, text_span, text, Vec::new())],
                // 命令行原样保留（命令名与参数的意思按命令而定，这里不拆）。
                Record::Command(_) => vec![arg(ArgName::Text, Some("command"), text_span, text, Vec::new())],
                Record::Debug { kind, .. } => {
                    let name = if *kind == cst::DEBUG_FILE { ArgName::SourceFile } else { ArgName::SourceLine };
                    vec![arg(name, None, text_span, text, Vec::new())]
                }
                Record::Other { .. } => vec![arg(ArgName::Unknown(0), None, text_span, text, Vec::new())],
            };
            instructions.push(Instruction {
                id: i as u64,
                span: span(at, len + 3),
                source_line: None,
                opcode: opcode(operation, variant, "cst", r.kind(), mnemonic),
                args,
                attributes: vec![attr("record_marker", u64::from(*payload.get(at).with_context(|| format!("CST record {i}"))?))],
            });
        }
        Ok(Script { ir_version: VERSION, format: "catsystem2.cst".to_owned(), format_version: 1, sections, instructions })
    }
}

// ---------------------------------------------------------------- KCS

const KCS_HEADER: usize = 0x34;

/// KCS 指令 → IR 操作（按 cs2.exe 分派表的处理函数核对过语义的用具名操作，其余 `unknown`）。
fn kcs_op(op: u8) -> (Operation, Option<Q>) {
    use Operation::{Basic, ControlFlow, Data, Runtime, Storage, Unknown};
    match op {
        0x00 => (Runtime(RuntimeOperation::NoOp), None),
        0x01 => (Basic(B::Add), None),
        0x02 => (Basic(B::Subtract), None),
        0x03 => (Basic(B::Multiply), None),
        0x04 => (Basic(B::Divide), None),
        0x05 => (Basic(B::Remainder), None),
        0x06 => (Basic(B::BitAnd), None),
        0x07 => (Basic(B::BitOr), None),
        0x08 => (Basic(B::BitNot), None),
        0x09 => (Basic(B::BitXor), None),
        0x0A => (Basic(B::ShiftLeft), None),
        0x0B => (Basic(B::ShiftRight), None),
        0x0C => (ControlFlow(C::LogicalNot), None),
        0x0D => (ControlFlow(C::LogicalAnd), None),
        0x0E => (ControlFlow(C::LogicalOr), None),
        0x0F => (ControlFlow(C::Greater), None),
        0x10 => (ControlFlow(C::Less), None),
        0x11 => (ControlFlow(C::GreaterEqual), None),
        0x12 => (ControlFlow(C::LessEqual), None),
        0x13 => (ControlFlow(C::Equal), None),
        0x14 => (ControlFlow(C::NotEqual), None),
        0x15 => (Storage(S::Store), Some(Q::Assign)),
        0x16 | 0x18 => (Storage(S::Store), Some(Q::Increment)),
        0x17 | 0x19 => (Storage(S::Store), Some(Q::Decrement)),
        0x1A => (Basic(B::Negate), None),
        0x1B => (Storage(S::Store), Some(Q::RemainderAssign)),
        0x1C => (Storage(S::Store), Some(Q::BitAndAssign)),
        0x1D => (Storage(S::Store), Some(Q::MultiplyAssign)),
        0x1E => (Storage(S::Store), Some(Q::AddAssign)),
        0x1F => (Storage(S::Store), Some(Q::SubtractAssign)),
        0x20 => (Storage(S::Store), Some(Q::DivideAssign)),
        0x21 => (Storage(S::Store), Some(Q::ShiftLeftAssign)),
        0x22 => (Storage(S::Store), Some(Q::ShiftRightAssign)),
        0x23 => (Storage(S::Store), Some(Q::BitXorAssign)),
        0x24 => (Storage(S::Store), Some(Q::BitOrAssign)),
        0x25 => (Storage(S::Push), None),
        0x26 | 0x2D => (Storage(S::Pop), None),
        0x27 => (ControlFlow(C::Branch), Some(Q::Zero)),
        0x28 => (ControlFlow(C::Branch), Some(Q::Nonzero)),
        0x29 => (ControlFlow(C::Jump), None),
        0x2A => (ControlFlow(C::Call), None),
        0x2B => (Runtime(RuntimeOperation::EngineCall), None),
        0x2C => (ControlFlow(C::Return), None),
        0x2E => (Storage(S::Reference), None),
        0x2F => (Storage(S::Load), None),
        0x34 | 0x35 => (ControlFlow(C::Branch), None),
        0x36 | 0x37 => (Basic(B::Convert), Some(Q::Float32)),
        0x38 | 0x39 => (Basic(B::Convert), Some(Q::Integer)),
        0x3A => (Storage(S::Duplicate), None),
        0x3B => (ControlFlow(C::Halt), None),
        0x3D => (Storage(S::Reference), Some(Q::Local)),
        0x3E => (Storage(S::Reference), None),
        0x41 => (Data(DataOperation::SourceLocation), None),
        // store_block、reserve、release、switch_pop、reset_stack、debug_addr / push / pop：语义未逐一核对。
        _ => (Unknown, None),
    }
}

/// 第 `index` 个操作数的参数名。
fn kcs_arg(op: u8, index: usize) -> ArgName {
    match (op, index) {
        (0x01..=0x07 | 0x09..=0x0B | 0x0D..=0x14, 0) => ArgName::Left,
        (0x01..=0x07 | 0x09..=0x0B | 0x0D..=0x14, 1) => ArgName::Right,
        (0x08 | 0x0C | 0x1A | 0x25 | 0x34 | 0x36..=0x39, 0) => ArgName::Value,
        (0x15..=0x24 | 0x26, 0) => ArgName::Destination,
        (0x15 | 0x1B..=0x24, 1) => ArgName::Source,
        (0x27..=0x2A, 0) | (0x34, 1) | (0x35, 2) => ArgName::Target,
        (0x2A..=0x2C, 1) | (0x2C, 0) => ArgName::ByteCount,
        (0x2B, 0) => ArgName::ProcedureId,
        (0x2E | 0x2F | 0x3E, 0) => ArgName::Source,
        (0x3E, 1) => ArgName::Index,
        (0x35, 0) => ArgName::Minimum,
        (0x35, 1) => ArgName::Maximum,
        (0x3D, 0) => ArgName::LocalOffset,
        (0x41, 0) => ArgName::SourceLine,
        (0x41, 1) => ArgName::SourceFile,
        _ => ArgName::Unknown(index as u64),
    }
}

/// 一个操作数：值按标志定（直接值是数，f32 保留位模式，跳转目标换算成资源内的代码地址；取内存的是 VM 存储区地址，
/// 保持整数；弹栈的是一个取栈表达式，4 字节占位值放在里面）。标志原样记在属性里。
/// 直接的跳转目标越界报错。
fn kcs_operand(op: u8, index: usize, a: Operand, at: usize, code_len: usize) -> Result<Arg> {
    let s = span(at, 5);
    let attributes = vec![attr("flag", u64::from(a.flag))];
    let value = if a.flag & Operand::POP != 0 {
        let pop = Token {
            opcode: opcode(Operation::Storage(S::Pop), Some(Q::StackArgument), "kcs.operand", a.flag, ""),
            span: s,
            args: vec![arg(ArgName::Value, None, span(at + 1, 4), Value::Unsigned(u64::from(a.value)), Vec::new())],
            raw: a.value.to_le_bytes().to_vec(),
        };
        Value::Expression(vec![pop])
    } else if a.is_direct() && kcs::branch_arg(op) == Some(index) {
        ensure!(
            (a.value as usize) < code_len,
            "{}",
            trf!("跳转目标 0x{:X} 超出代码（0x{code_len:X}）", "jump target 0x{:X} is outside the code (0x{code_len:X})", a.value)
        );
        Value::CodeAddress((KCS_HEADER + a.value as usize) as u64)
    } else if a.is_direct() && a.flag & 0x0F == 4 {
        Value::Float32Bits(a.value)
    } else {
        Value::Unsigned(u64::from(a.value))
    };
    Ok(arg(kcs_arg(op, index), kcs::disasm_role(op, index), s, value, attributes))
}

impl kcs::Script {
    /// 无损转成 IR：每条指令一条（区间 = 1 字节 opcode + 5 字节 × 操作数个数）；解不出的字节码报错。
    pub fn to_ir(&self) -> Result<Script> {
        let table = self.table()?;
        let header = self.header_bytes(table.len())?;
        let code_at = header.len();
        let table_at = code_at + self.code.len();
        let sections = vec![
            Section { name: "header".to_owned(), span: span(0, code_at), raw: header },
            Section { name: "code".to_owned(), span: span(code_at, self.code.len()), raw: self.code.clone() },
            Section { name: "string_table".to_owned(), span: span(table_at, table.len()), raw: table },
        ];
        let insns = kcs::decode_all(&self.code)?;
        let mut instructions = Vec::with_capacity(insns.len());
        for (i, insn) in insns.iter().enumerate() {
            let at = code_at + insn.offset;
            let (operation, variant) = kcs_op(insn.op);
            let mnemonic = kcs::op_info(insn.op).map_or("", |(n, _)| n);
            let operand = |(j, a): (usize, &Operand)| {
                kcs_operand(insn.op, j, *a, at + 1 + j * 5, self.code.len()).with_context(|| format!("KCS 0x{:X} {mnemonic}", insn.offset))
            };
            let args = insn.args.iter().enumerate().map(operand).collect::<Result<_>>()?;
            instructions.push(Instruction {
                id: i as u64,
                span: span(at, 1 + insn.args.len() * 5),
                source_line: None,
                opcode: opcode(operation, variant, "kcs", insn.op, mnemonic),
                args,
                attributes: Vec::new(),
            });
        }
        Ok(Script { ir_version: VERSION, format: "catsystem2.kcs".to_owned(), format_version: 2, sections, instructions })
    }
}

#[cfg(test)]
mod tests {
    use vnab_core::ir::{Operation, TextOperation};

    /// 样本里每个 CST、KCS 都能转：指令数与原解析一致，区间互不重叠、落在对应的节里，并覆盖原解析的全部字节。
    #[test]
    #[ignore = "需要样本游戏（VNAB_CS_SAMPLES）"]
    fn sample_scripts_to_ir() {
        let (mut cst, mut kcs) = (0, 0);
        for root in crate::samples::games() {
            let key = crate::int::game_key(&root).unwrap();
            for p in crate::game::archives(&root).unwrap() {
                let arc = crate::game::OpenInt::open(&p, key).unwrap();
                for (i, e) in arc.archive.entries.iter().enumerate() {
                    if !matches!(crate::game::ext_of(&e.name).as_str(), "cst" | "kcs") {
                        continue;
                    }
                    let b = arc.read(i).unwrap();
                    let name = format!("{}/{}", arc.name(), e.name);
                    if crate::cst::is_cst(&b) {
                        let s = crate::cst::Scene::parse(&b).unwrap();
                        let ir = s.to_ir().unwrap_or_else(|e| panic!("{name}: {e:#}"));
                        assert_eq!(ir.instructions.len(), s.records.len(), "{name}");
                        let pool = ir.sections.iter().find(|x| x.name == "text_pool").unwrap();
                        let mut spans: Vec<_> = ir.instructions.iter().map(|x| (x.span.offset, x.span.size)).collect();
                        spans.sort_unstable();
                        let mut end = pool.span.offset;
                        for (o, n) in &spans {
                            assert!(*o >= end, "{name}: overlap at {o}");
                            end = o + n;
                        }
                        assert!(end <= pool.span.offset + pool.span.size, "{name}");
                        let covered: u64 = spans.iter().map(|x| x.1).sum();
                        assert_eq!(covered, pool.span.size, "{name}: pool coverage");
                        // 正文、说话人都映射成 show_text。
                        let shows = ir.instructions.iter().filter(|x| x.opcode.operation == Operation::Text(TextOperation::Show)).count();
                        let texts = s.records.iter().filter(|r| matches!(r, crate::cst::Record::Message(_) | crate::cst::Record::Name(_))).count();
                        assert_eq!(shows, texts, "{name}");
                        cst += 1;
                    } else if crate::kcs::is_kcs(&b) {
                        let s = crate::kcs::Script::parse(&b).unwrap();
                        let ir = s.to_ir().unwrap_or_else(|e| panic!("{name}: {e:#}"));
                        assert_eq!(ir.instructions.len(), crate::kcs::decode_all(&s.code).unwrap().len(), "{name}");
                        let code = ir.sections.iter().find(|x| x.name == "code").unwrap();
                        assert_eq!(code.raw, s.code, "{name}");
                        // 指令区间首尾相接，正好覆盖代码节。
                        let mut at = code.span.offset;
                        for x in &ir.instructions {
                            assert_eq!(x.span.offset, at, "{name}");
                            at += x.span.size;
                        }
                        assert_eq!(at, code.span.offset + code.span.size, "{name}");
                        kcs += 1;
                    }
                }
            }
        }
        eprintln!("CST {cst}, KCS {kcs}");
        assert!(cst + kcs > 0);
    }

    /// 构造的小剧本：记录 → 指令，区间与文本。
    #[test]
    fn small_scene() {
        use crate::cst::{Record, Scene};
        let s = Scene::new(
            vec![Record::Name("A".into()), Record::Message("hello".into()), Record::Input, Record::Command("bg 0 x".into())],
            crate::text::Codepage::Cp932,
        );
        let built = Scene::parse(&s.build().unwrap()).unwrap();
        let ir = built.to_ir().unwrap();
        assert_eq!(ir.instructions.len(), 4);
        assert_eq!(ir.instructions[1].opcode.native_mnemonic.as_deref(), Some("msg"));
        assert_eq!(ir.instructions[1].span.size, 5 + 3);
        assert!(matches!(&ir.instructions[1].args[0].value, vnab_core::ir::Value::Text(t) if t == "hello"));
        assert_eq!(ir.instructions[3].opcode.operation.name(), "engine_call");
    }
}
