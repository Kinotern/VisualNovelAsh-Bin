//! 脚本 → 通用脚本 IR（`vnab_core::ir`，无损）：每条指令一条，表达式是后缀记号，原始字节都留在节里。
//!
//! 共享操作只用已经核实的几种：流程（IF / ELSE / LOOP / GO / GOSUB / RETURN）、
//! 赋值（LET）、正文（WORD），其余是 `engine_call`，原名在 `native_mnemonic`。

use anyhow::{Context, Result};
use vnab_core::encoding::{self, Codepage};
use vnab_core::ir::{
    Arg as IrArg, ArgName, Attribute, BasicOperation, ControlFlowOperation, Instruction, Opcode, Operation, Qualifier, RuntimeOperation, Script as IrScript,
    Section, Span, StorageOperation, TextOperation, Token, VERSION, Value,
};

use crate::asm;
use crate::expr;
use crate::script::{Arg, Script};
use crate::tables::Commands;

const HEADER: usize = 32;

fn span(at: usize, len: usize) -> Span {
    Span { offset: at as u64, size: len as u64 }
}

fn opcode(operation: Operation, namespace: &str, code: u32, mnemonic: Option<String>) -> Opcode {
    Opcode { operation, variant: None, namespace: namespace.to_owned(), code, native_mnemonic: mnemonic }
}

fn plain(name: ArgName, at: usize, len: usize, value: Value) -> IrArg {
    IrArg { name, native_name: None, span: span(at, len), value, attributes: Vec::new() }
}

/// 命令 → 共享操作。
fn operation(name: Option<&str>) -> Operation {
    use ControlFlowOperation as C;
    match name {
        Some("GO") => Operation::ControlFlow(C::Jump),
        Some("GOSUB") => Operation::ControlFlow(C::Call),
        Some("IF" | "ELSE") => Operation::ControlFlow(C::Branch),
        Some("RETURN") => Operation::ControlFlow(C::Return),
        Some("LET") => Operation::Storage(StorageOperation::Store),
        Some("WORD") => Operation::Text(TextOperation::Show),
        Some(_) => Operation::Runtime(RuntimeOperation::EngineCall),
        None => Operation::Unknown,
    }
}

/// 参数 → 名字。
fn argument(name: Option<&str>, a: &Arg, n: usize) -> ArgName {
    match (name, n) {
        (Some("IF" | "ELSE"), 0) => ArgName::Condition,
        (Some("IF" | "ELSE"), 1) if a.ty == 0 => ArgName::NextBranchTarget,
        (Some("IF" | "ELSE"), 2) | (Some("LOOP"), 1) if a.ty == 0 => ArgName::EndTarget,
        (Some("LET"), 0) => ArgName::Destination,
        (Some("LET"), 1) | (Some("_"), 0) => ArgName::Value,
        (Some("GO" | "GOSUB"), 0) => ArgName::Target,
        (Some("WORD"), 0) => ArgName::Text,
        (Some("RETURNCODE"), _) => ArgName::ReturnCode,
        _ => ArgName::Unknown(u64::from(a.id)),
    }
}

/// 表达式记号 → IR。
fn tokens(v: &[u8], at: usize, cp: Codepage) -> Option<Vec<Token>> {
    use BasicOperation as B;
    use ControlFlowOperation as C;
    use StorageOperation as S;
    let mut pos = at;
    let mut out = Vec::new();
    for t in expr::tokens(v)? {
        let data = pos + 3;
        let (op, variant) = match t.code {
            b'B' | b'W' | b'I' | b'L' => (Operation::Storage(S::Push), Some(Qualifier::Integer)),
            b'F' => (Operation::Storage(S::Push), Some(Qualifier::Float64)),
            b'M' => (Operation::Storage(S::Push), Some(Qualifier::Text)),
            b'H' => (Operation::Storage(S::Load), Some(Qualifier::Variable)),
            b'V' => (Operation::Storage(S::IndexBegin), Some(Qualifier::Variable)),
            b'v' => (Operation::Storage(S::Reference), Some(Qualifier::Variable)),
            b')' => (Operation::Storage(S::IndexEnd), None),
            b',' => (Operation::Storage(S::IndexSeparator), None),
            b'+' => (Operation::Basic(B::Add), None),
            b'-' => (Operation::Basic(B::Subtract), None),
            b'*' => (Operation::Basic(B::Multiply), None),
            b'/' => (Operation::Basic(B::Divide), None),
            b'%' => (Operation::Basic(B::Remainder), None),
            b'R' => (Operation::Basic(B::Negate), None),
            b'A' => (Operation::Basic(B::BitAnd), None),
            b'O' => (Operation::Basic(B::BitOr), None),
            b'^' => (Operation::Basic(B::BitXor), None),
            b's' => (Operation::Basic(B::Convert), Some(Qualifier::Text)),
            b'i' => (Operation::Basic(B::Convert), Some(Qualifier::Number)),
            b'=' => (Operation::ControlFlow(C::Equal), None),
            b'!' => (Operation::ControlFlow(C::NotEqual), None),
            b'<' => (Operation::ControlFlow(C::Less), None),
            b'>' => (Operation::ControlFlow(C::Greater), None),
            b'S' => (Operation::ControlFlow(C::LessEqual), None),
            b'Z' => (Operation::ControlFlow(C::GreaterEqual), None),
            b'&' => (Operation::ControlFlow(C::LogicalAnd), None),
            b'|' => (Operation::ControlFlow(C::LogicalOr), None),
            _ => (Operation::Unknown, None),
        };
        let mut args = Vec::new();
        match (t.code, t.data) {
            (b'B' | b'W' | b'I' | b'L', d) => {
                if let Some(v) = expr::integer(&t) {
                    args.push(plain(ArgName::Value, data, d.len(), Value::Integer(v)));
                }
            }
            (b'F', d) => {
                if let Ok(x) = <[u8; 8]>::try_from(d) {
                    let bits = u64::from_le_bytes(x);
                    // TOML 的整数是 i64：放不下的（负数）留原字节。
                    let v = if i64::try_from(bits).is_ok() { Value::Float64Bits(bits) } else { Value::Bytes(d.to_vec()) };
                    args.push(plain(ArgName::Value, data, 8, v));
                }
            }
            (b'M', d) => {
                let v = expr::string_bytes(d, cp).map_or_else(|| Value::Bytes(d.to_vec()), |b| Value::Text(encoding::decode(&b, cp)));
                args.push(plain(ArgName::Value, data, d.len(), v));
            }
            (b'H' | b'V' | b'v', [sigil, lo, hi]) => {
                args.push(plain(ArgName::Sigil, data, 1, Value::Text(char::from(*sigil).to_string())));
                args.push(plain(ArgName::VariableId, data + 1, 2, Value::Unsigned(u64::from(u16::from_le_bytes([*lo, *hi])))));
            }
            (b')', [n]) => args.push(plain(ArgName::Index, data, 1, Value::Unsigned(u64::from(*n)))),
            (_, []) => {}
            (_, d) => args.push(plain(ArgName::Unknown(0), data, d.len(), Value::Bytes(d.to_vec()))),
        }
        let mut oc = opcode(op, "yuris.expression", u32::from(t.code), None);
        oc.variant = variant;
        let len = 3 + t.data.len();
        out.push(Token { opcode: oc, span: span(pos, len), args, raw: t.data.to_vec() });
        pos += len;
    }
    Some(out)
}

/// 无损转换：四个节（指令、参数、数据、行号，都是解开异或后的），每条指令一条。
pub fn to_ir(s: &Script, commands: &Commands, cp: Codepage) -> Result<IrScript> {
    let insts: Vec<u8> = s.insts.iter().flat_map(|i| [i.op, i.argc, i.flags as u8, (i.flags >> 8) as u8]).collect();
    let mut args = Vec::with_capacity(s.args.len() * 12);
    for a in &s.args {
        args.extend(a.id.to_le_bytes());
        args.extend([a.ty, a.oper]);
        args.extend(a.len.to_le_bytes());
        args.extend(a.off.to_le_bytes());
    }
    let lines: Vec<u8> = s.lines.iter().flat_map(|l| l.to_le_bytes()).collect();
    let (args_at, data_at) = (HEADER + insts.len(), HEADER + insts.len() + args.len());
    let sections = vec![
        Section { name: "instructions".into(), span: span(HEADER, insts.len()), raw: insts },
        Section { name: "arguments".into(), span: span(args_at, args.len()), raw: args },
        Section { name: "data".into(), span: span(data_at, s.data.len()), raw: s.data.clone() },
        Section { name: "lines".into(), span: span(data_at + s.data.len(), lines.len()), raw: lines },
    ];
    let mut instructions = Vec::with_capacity(s.insts.len());
    for (i, inst, first, list) in s.each() {
        let name = commands.name(inst.op);
        let known = name.with_context(|| trf!("第 {i} 条指令：命令表里没有命令 {}", "instruction {i}: no command {} in the command table", inst.op))?;
        let mut out = Vec::with_capacity(list.len());
        for (n, a) in list.iter().enumerate() {
            let at = args_at + (first + n) * 12;
            let data = data_at + a.off as usize;
            let value = if asm::is_jump(known, n, a) {
                Value::InstructionTarget(u64::from(a.len))
            } else if !asm::has_data(known, n, a) {
                Value::Unsigned(u64::from(a.len))
            } else {
                let v =
                    s.value(a).with_context(|| trf!("第 {i} 条指令（{known}）的参数数据越界", "argument data of instruction {i} ({known}) is out of range"))?;
                match known {
                    "WORD" => Value::Text(encoding::decode(v, cp)),
                    _ => tokens(v, data, cp).map_or_else(|| Value::Bytes(v.to_vec()), Value::Expression),
                }
            };
            let native = u8::try_from(a.id).ok().and_then(|id| commands.param(inst.op, id)).map(|p| p.name.clone());
            let attribute = |name: &str, value: u64| Attribute { name: name.to_owned(), value };
            out.push(IrArg {
                name: argument(name, a, n),
                native_name: native,
                span: span(at, 12),
                value,
                attributes: vec![attribute("id", u64::from(a.id)), attribute("type", u64::from(a.ty)), attribute("operator", u64::from(a.oper))],
            });
        }
        instructions.push(Instruction {
            id: i as u64,
            span: span(HEADER + i * 4, 4),
            source_line: s.lines.get(i).copied(),
            opcode: opcode(operation(name), "yuris.command", u32::from(inst.op), name.map(str::to_owned)),
            args: out,
            attributes: vec![Attribute { name: "flags".to_owned(), value: u64::from(inst.flags) }],
        });
    }
    Ok(IrScript { ir_version: VERSION, format: "yuris.ystb".to_owned(), format_version: s.version, sections, instructions })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::asm::{self, tests::commands};

    #[test]
    fn commands_map_to_operations() {
        let c = commands();
        let s = asm::assemble(asm::tests::TEXT, &c).unwrap().script;
        let ir = to_ir(&s, &c, Codepage::Cp932).unwrap();
        assert_eq!(ir.instructions.len(), s.insts.len());
        let names: Vec<String> = ir.instructions.iter().map(|i| i.opcode.operation.name().to_owned()).collect();
        assert_eq!(names[0], Operation::Storage(StorageOperation::Store).name());
        assert!(ir.instructions.iter().any(|i| matches!(&i.args.first().map(|a| &a.value), Some(Value::Text(t)) if t.starts_with("「こんにちは」"))));
        let total: usize = ir.sections.iter().map(|x| x.raw.len()).sum();
        assert_eq!(total + 32, s.build([0; 4]).unwrap().len());
        assert!(toml::to_string(&ir).is_ok());
        // 数据越界、没有的命令：报错。
        let mut bad = s.clone();
        bad.args[0].off = 1 << 20;
        assert!(to_ir(&bad, &c, Codepage::Cp932).is_err());
        let mut bad = s;
        bad.insts[0].op = 200;
        assert!(to_ir(&bad, &c, Codepage::Cp932).is_err());
    }
}
