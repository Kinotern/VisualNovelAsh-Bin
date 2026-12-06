//! BGI 脚本无损 IR 转换（`vnab_core::ir::Script`，供移植数据包保真层 `ir/` 使用）。

use vnab_core::ir::{Arg, ArgName, Attribute, Instruction, Opcode, Script, Section, Span, VERSION, Value};

use crate::script::bp::{BpArg, BpScript};
use crate::script::opcodes::{format_v1_name, ir_compact, ir_compiled, ir_compiled_arg};
use crate::script::v1::{V1Script, V1Val};

fn make_section(name: &str, offset: usize, bytes: &[u8]) -> Section {
    Section { name: name.to_owned(), span: Span { offset: offset as u64, size: bytes.len() as u64 }, raw: bytes.to_vec() }
}

/// 将解析后的 `BurikoCompiledScriptVer1.00` 脚本转为无损 IR。
#[must_use]
pub fn from_v1(raw_bytes: &[u8], parsed: &V1Script) -> Script {
    let base = parsed.code_base;
    let mut instructions = Vec::with_capacity(parsed.insts.len());
    for (id, inst) in parsed.insts.iter().enumerate() {
        let (operation, variant) = ir_compiled(inst.op);
        let native_name = format_v1_name(inst.op);
        let mut args = Vec::with_capacity(inst.args.len());
        for (ai, val) in inst.args.iter().enumerate() {
            let arg_off = (base + inst.offset + 4 + ai * 4) as u64;
            let mut attrs = Vec::new();
            let ir_val = match val {
                V1Val::I32(v) => Value::Integer(i64::from(*v)),
                V1Val::U32(v) => Value::Integer(i64::from(*v)),
                V1Val::CodeOffset(t) => Value::CodeAddress((base + *t as usize) as u64),
                V1Val::String { offset, text, .. } => {
                    attrs.push(Attribute { name: "string_offset".to_owned(), value: (base + *offset as usize) as u64 });
                    Value::Text(text.clone())
                }
            };
            args.push(Arg { name: ir_compiled_arg(inst.op, ai), native_name: None, span: Span { offset: arg_off, size: 4 }, value: ir_val, attributes: attrs });
        }
        instructions.push(Instruction {
            id: id as u64,
            span: Span { offset: (base + inst.offset) as u64, size: inst.size as u64 },
            source_line: None,
            opcode: Opcode { namespace: "bgi.compiled".to_owned(), code: inst.op, operation, variant, native_mnemonic: Some(native_name) },
            args,
            attributes: Vec::new(),
        });
    }
    Script {
        ir_version: VERSION,
        format: "script/bgi/compiled".to_owned(),
        format_version: 100,
        sections: vec![make_section("header", 0, &raw_bytes[..base]), make_section("program", base, &raw_bytes[base..])],
        instructions,
    }
}

/// 将解析后的 `._bp` 紧凑脚本转为无损 IR。
#[must_use]
pub fn from_bp(raw_bytes: &[u8], parsed: &BpScript) -> Script {
    let base = parsed.code_base;
    let mut instructions = Vec::with_capacity(parsed.insts.len());
    for (id, inst) in parsed.insts.iter().enumerate() {
        let low_op = if inst.opcode <= 0xFF { inst.opcode as u8 } else { (inst.opcode >> 8) as u8 };
        let (operation, variant) = ir_compact(low_op);
        let mut args = Vec::with_capacity(inst.args.len());
        for (ai, a) in inst.args.iter().enumerate() {
            let mut attrs = Vec::new();
            let (name, value) = match a {
                BpArg::Int(v) => (ArgName::Unknown(ai as u64), Value::Integer(*v)),
                BpArg::Tagged { tag, value } => {
                    attrs.push(Attribute { name: "width_tag".to_owned(), value: *tag });
                    (ArgName::Unknown(ai as u64), Value::Integer(*value))
                }
                BpArg::Bytes(b) => (ArgName::Data, Value::Bytes(b.clone())),
                BpArg::CodeTarget(t) => (ArgName::Target, Value::CodeAddress((base + *t) as u64)),
                BpArg::DataString { target, text, .. } => {
                    attrs.push(Attribute { name: "data_offset".to_owned(), value: (base + *target) as u64 });
                    (ArgName::Text, Value::Text(text.clone()))
                }
            };
            args.push(Arg { name, native_name: None, span: Span { offset: (base + inst.offset) as u64, size: inst.size as u64 }, value, attributes: attrs });
        }
        instructions.push(Instruction {
            id: id as u64,
            span: Span { offset: (base + inst.offset) as u64, size: inst.size as u64 },
            source_line: None,
            opcode: Opcode { namespace: "bgi.compact".to_owned(), code: inst.opcode, operation, variant, native_mnemonic: None },
            args,
            attributes: Vec::new(),
        });
    }
    let end = (base + parsed.length).min(raw_bytes.len());
    let mut sections =
        vec![make_section("header", 0, &raw_bytes[..base.min(raw_bytes.len())]), make_section("program", base, &raw_bytes[base.min(raw_bytes.len())..end])];
    if end < raw_bytes.len() {
        sections.push(make_section("trailing", end, &raw_bytes[end..]));
    }
    Script { ir_version: VERSION, format: "script/bgi/compact".to_owned(), format_version: 1, sections, instructions }
}
