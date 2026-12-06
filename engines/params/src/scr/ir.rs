//! 脚本 → 通用 IR（`vnab_core::ir`）。无损：每条指令一条 IR 指令，字节区间、
//! 原生 opcode、助记符都保留；文件头、`[SAVE]`、`[LAYER]` 表和图层数据作为节区原样带上。
//!
//! 文本 / 选单的操作数长度取决于 params.dat（两组音效的个数），所以和 [`Script::build`] 一样要 [`SoundLayout`]。
//! 语义映射对照引擎指令表。

use anyhow::Result;
use vnab_core::ir::{
    Arg, ArgName, Attribute, AudioOperation, BasicOperation, ControlFlowOperation, ImageOperation, Instruction, Opcode, Operation, Qualifier, RuntimeOperation,
    Script as IrScript, Section, Span, StorageOperation, TextOperation, VERSION, Value,
};

use super::{Op, Script, SoundLayout, Text, UpdateTail, ops};

/// 原生 opcode 的命名空间。
pub const NAMESPACE: &str = "params.scr";
/// IR 文档的格式名。
pub const FORMAT: &str = "params.scr";

/// 顺着操作数往后取字节区间。
struct Cursor(u64);

impl Cursor {
    fn take(&mut self, n: u64) -> Span {
        let s = Span { offset: self.0, size: n };
        self.0 += n;
        s
    }
}

fn arg(name: ArgName, span: Span, value: Value) -> Arg {
    Arg { name, native_name: None, span, value, attributes: Vec::new() }
}

fn attr(mut a: Arg, name: &str, value: u64) -> Arg {
    a.attributes.push(Attribute { name: name.to_owned(), value });
    a
}

fn int(v: impl Into<i64>) -> Value {
    Value::Integer(v.into())
}

fn uns(v: impl Into<u64>) -> Value {
    Value::Unsigned(v.into())
}

/// 跳转目标：非负是本文件里的字节偏移，负数是“不跳转”，保留原整数。
fn target(v: i32) -> Value {
    u64::try_from(v).map_or(Value::Integer(i64::from(v)), Value::CodeAddress)
}

fn i32_group(c: &mut Cursor, list: &[i32], name: fn(u64) -> ArgName) -> Vec<Arg> {
    list.iter().enumerate().map(|(i, &v)| arg(name(i as u64), c.take(4), int(v))).collect()
}

/// text / menu 共有的参数。
fn text_args(c: &mut Cursor, t: &Text, out: &mut Vec<Arg>) {
    out.push(arg(ArgName::MessageIndex, c.take(4), int(t.message)));
    out.push(arg(ArgName::Layer, c.take(4), int(t.layers)));
    out.push(arg(ArgName::ResourceId, c.take(4), int(t.music)));
    let start = c.0;
    let first = i32_group(c, &t.sounds1, ArgName::ValueAt);
    out.push(arg(ArgName::Unknown(0), Span { offset: start, size: c.0 - start }, Value::Group(first)));
    let start = c.0;
    let second = i32_group(c, &t.sounds2, ArgName::ValueAt);
    out.push(arg(ArgName::Unknown(1), Span { offset: start, size: c.0 - start }, Value::Group(second)));
    out.push(arg(ArgName::EffectId, c.take(4), int(t.effect)));
    out.push(arg(ArgName::Index, c.take(4), int(t.save)));
}

/// calc 的运算（`disasm::ASSIGN_OPS` 的顺序）。
fn assign_operation(op: u8) -> (Operation, Option<Qualifier>) {
    match op {
        0 => (Operation::Storage(StorageOperation::Store), Some(Qualifier::Assign)),
        1 => (Operation::Basic(BasicOperation::Add), None),
        2 => (Operation::Basic(BasicOperation::Subtract), None),
        3 => (Operation::Basic(BasicOperation::Multiply), None),
        4 => (Operation::Basic(BasicOperation::Divide), None),
        5 => (Operation::Basic(BasicOperation::Remainder), None),
        6 => (Operation::Basic(BasicOperation::BitAnd), None),
        7 => (Operation::Basic(BasicOperation::BitOr), None),
        8 => (Operation::Basic(BasicOperation::BitXor), None),
        9 => (Operation::Basic(BasicOperation::BitNot), None),
        10 => (Operation::Basic(BasicOperation::ShiftLeft), None),
        11 => (Operation::Basic(BasicOperation::ShiftRight), None),
        _ => (Operation::Unknown, None),
    }
}

/// compare 的比较（`disasm::COMPARE_OPS` 的顺序）。
fn compare_operation(op: u8) -> Operation {
    match op {
        0 => Operation::ControlFlow(ControlFlowOperation::Equal),
        1 => Operation::ControlFlow(ControlFlowOperation::NotEqual),
        2 => Operation::ControlFlow(ControlFlowOperation::Less),
        3 => Operation::ControlFlow(ControlFlowOperation::LessEqual),
        4 => Operation::ControlFlow(ControlFlowOperation::Greater),
        5 => Operation::ControlFlow(ControlFlowOperation::GreaterEqual),
        6 => Operation::ControlFlow(ControlFlowOperation::LogicalAnd),
        7 => Operation::ControlFlow(ControlFlowOperation::LogicalOr),
        _ => Operation::Unknown,
    }
}

/// `dest = lhs op rhs` 的五个操作数；左右操作数带上种类（flags 的低 / 高 4 位）。
fn binary_args(c: &mut Cursor, flags: u8, op: u8, dest: u16, lhs: i32, rhs: i32) -> Vec<Arg> {
    vec![
        arg(ArgName::Flags, c.take(1), uns(flags)),
        arg(ArgName::Operator, c.take(1), uns(op)),
        arg(ArgName::Destination, c.take(2), uns(dest)),
        attr(arg(ArgName::Left, c.take(4), int(lhs)), "kind", u64::from(flags & 0x0F)),
        attr(arg(ArgName::Right, c.take(4), int(rhs)), "kind", u64::from(flags >> 4)),
    ]
}

/// 一条指令的 IR 操作和参数。`c` 指向操作数开头。
fn convert(op: &Op, c: &mut Cursor) -> (Operation, Option<Qualifier>, Vec<Arg>) {
    use ControlFlowOperation as F;
    let call = Operation::Runtime(RuntimeOperation::EngineCall);
    match op {
        Op::Assign { flags, op, dest, lhs, rhs } => {
            let (operation, variant) = assign_operation(*op);
            (operation, variant, binary_args(c, *flags, *op, *dest, *lhs, *rhs))
        }
        Op::Compare { flags, op, dest, lhs, rhs } => (compare_operation(*op), None, binary_args(c, *flags, *op, *dest, *lhs, *rhs)),
        Op::SetFlag(v) | Op::ClearFlag(v) => {
            let on = matches!(op, Op::SetFlag(_));
            let derived = Span { offset: c.0 + 2, size: 0 };
            let args = vec![arg(ArgName::VariableId, c.take(2), uns(*v)), arg(ArgName::Value, derived, int(i64::from(on)))];
            (Operation::Storage(StorageOperation::Store), Some(Qualifier::Flag), args)
        }
        Op::End => (Operation::ControlFlow(F::Halt), None, Vec::new()),
        Op::Wait { flags, value, aux } => {
            let mut args = vec![arg(ArgName::Flags, c.take(1), uns(*flags)), arg(ArgName::Duration, c.take(2), uns(*value))];
            if let Some(a) = aux {
                args.push(arg(ArgName::Unknown(0), c.take(2), uns(*a)));
            }
            (Operation::Runtime(RuntimeOperation::Wait), None, args)
        }
        Op::Update { layers, effect, flags, tail } => {
            let mut args = vec![
                arg(ArgName::Layer, c.take(4), int(*layers)),
                arg(ArgName::EffectId, c.take(4), int(*effect)),
                arg(ArgName::Flags, c.take(1), uns(*flags)),
            ];
            match tail {
                UpdateTail::None => {}
                UpdateTail::Status(s) => args.push(arg(ArgName::State, c.take(4), uns(*s))),
                UpdateTail::Resource(r) => args.push(arg(ArgName::ResourceId, c.take(4), int(*r))),
                UpdateTail::Positions(list) => {
                    let start = c.0;
                    let count = arg(ArgName::Count, c.take(1), uns(list.len() as u64));
                    let items: Vec<Arg> = list
                        .iter()
                        .enumerate()
                        .map(|(i, &(layer, x, y))| {
                            let at = c.0;
                            let fields = vec![
                                arg(ArgName::Layer, c.take(1), uns(layer)),
                                arg(ArgName::OffsetX, c.take(2), int(x)),
                                arg(ArgName::OffsetY, c.take(2), int(y)),
                            ];
                            arg(ArgName::ValueAt(i as u64), Span { offset: at, size: 5 }, Value::Group(fields))
                        })
                        .collect();
                    args.push(count);
                    args.push(arg(ArgName::Values, Span { offset: start + 1, size: c.0 - start - 1 }, Value::Group(items)));
                }
            }
            (Operation::Image(ImageOperation::Draw), None, args)
        }
        Op::Text(t) => {
            let mut args = Vec::new();
            text_args(c, t, &mut args);
            (Operation::Text(TextOperation::Show), None, args)
        }
        Op::Menu { mode, choices, text } => {
            let mut args = vec![arg(ArgName::Mode, c.take(1), int(*mode)), arg(ArgName::Count, c.take(1), uns(choices.len() as u64))];
            let start = c.0;
            let list = i32_group(c, choices, ArgName::Choice);
            args.push(arg(ArgName::ChoiceTargets, Span { offset: start, size: c.0 - start }, Value::Group(list)));
            text_args(c, text, &mut args);
            (Operation::ControlFlow(F::ShowChoices), None, args)
        }
        Op::Sound { port, resource } => (
            Operation::Audio(AudioOperation::Play),
            None,
            vec![arg(ArgName::Channel, c.take(1), int(*port)), arg(ArgName::ResourceId, c.take(4), int(*resource))],
        ),
        Op::Music(r) => (Operation::Audio(AudioOperation::Play), Some(Qualifier::Music), vec![arg(ArgName::ResourceId, c.take(4), int(*r))]),
        Op::Jump(t) => (Operation::ControlFlow(F::Jump), None, vec![arg(ArgName::Target, c.take(4), target(*t))]),
        Op::FileJump { flags, script, entry } => {
            let mut args = vec![arg(ArgName::Flags, c.take(1), uns(*flags)), arg(ArgName::ScriptId, c.take(4), int(*script))];
            if let Some(e) = entry {
                // 别的脚本里的偏移：不是本文件地址，保留整数。
                args.push(arg(ArgName::Target, c.take(4), int(*e)));
            }
            (Operation::ControlFlow(F::Jump), None, args)
        }
        Op::JumpIf { when, flags, cond, target: t } => {
            let args =
                vec![arg(ArgName::Flags, c.take(1), uns(*flags)), arg(ArgName::Condition, c.take(2), uns(*cond)), arg(ArgName::Target, c.take(4), target(*t))];
            (Operation::ControlFlow(F::Branch), Some(if *when { Qualifier::Nonzero } else { Qualifier::Zero }), args)
        }
        Op::FileCall { flags, script } | Op::FollowJump { flags, script } => {
            (Operation::ControlFlow(F::Call), None, vec![arg(ArgName::Flags, c.take(1), uns(*flags)), arg(ArgName::ScriptId, c.take(4), int(*script))])
        }
        Op::FileReturn | Op::Return => (Operation::ControlFlow(F::Return), None, Vec::new()),
        Op::Call(t) => (Operation::ControlFlow(F::Call), None, vec![arg(ArgName::Target, c.take(4), target(*t))]),
        Op::Program { flags, command } => (call, None, vec![arg(ArgName::Flags, c.take(1), uns(*flags)), arg(ArgName::Command, c.take(2), uns(*command))]),
        Op::Title(bytes) => {
            let len = arg(ArgName::TitleLength, c.take(1), uns(bytes.len() as u64));
            // 编码由反汇编文本的 .encoding 决定，这里保留原始字节。
            (call, None, vec![len, arg(ArgName::Title, c.take(bytes.len() as u64), Value::Bytes(bytes.clone()))])
        }
        Op::Scene(v) => (call, None, vec![arg(ArgName::Id, c.take(2), uns(*v))]),
        Op::DateWindow | Op::DatePlaceReset => (call, None, Vec::new()),
        Op::SavePoint(v) => (call, None, vec![arg(ArgName::Index, c.take(4), int(*v))]),
        Op::Voice(list) => {
            let count = arg(ArgName::Count, c.take(1), uns(list.len() as u64));
            let start = c.0;
            let items = i32_group(c, list, ArgName::ValueAt);
            (
                Operation::Audio(AudioOperation::Play),
                Some(Qualifier::Voice),
                vec![count, arg(ArgName::Values, Span { offset: start, size: c.0 - start }, Value::Group(items))],
            )
        }
        Op::Nop(bytes) => {
            let args = if bytes.is_empty() { Vec::new() } else { vec![arg(ArgName::Padding, c.take(bytes.len() as u64), Value::Bytes(bytes.clone()))] };
            (Operation::Runtime(RuntimeOperation::NoOp), None, args)
        }
    }
}

/// `[SCR-Ver5.3]` → 53。
fn format_version(header: &str) -> u32 {
    let digits: String = header.chars().filter(char::is_ascii_digit).collect();
    match digits.len() {
        1 => digits.parse::<u32>().map_or(0, |v| v * 10),
        _ => digits.parse().unwrap_or(0),
    }
}

impl Script {
    /// 无损转换成通用 IR。`sounds` 同 [`Script::build`]（文本指令两组音效的个数）。
    pub fn to_ir(&self, sounds: SoundLayout) -> Result<IrScript> {
        let bytes = self.build(sounds)?;
        let code_start = self.header.len() as u64 + 4;
        let mut at = code_start;
        let mut instructions = Vec::with_capacity(self.code.len());
        for (id, ins) in self.code.iter().enumerate() {
            let size = ops::encoded_len(&ins.op, sounds)? as u64 + 4;
            let mut c = Cursor(at + 4);
            let (operation, variant, args) = convert(&ins.op, &mut c);
            let opcode = Opcode {
                operation,
                variant,
                namespace: NAMESPACE.to_owned(),
                code: u32::from(ins.op.opcode()),
                native_mnemonic: Some(ins.op.name().to_owned()),
            };
            instructions.push(Instruction { id: id as u64, span: Span { offset: at, size }, source_line: None, opcode, args, attributes: Vec::new() });
            at += size;
        }
        let section = |name: &str, from: u64, to: u64| {
            let raw = bytes.get(from as usize..to as usize).map(<[u8]>::to_vec).unwrap_or_default();
            Section { name: name.to_owned(), span: Span { offset: from, size: to - from }, raw }
        };
        let code_end = at;
        let save_end = code_end + 6 + 4 + 4 * self.saves.len() as u64;
        let layer_end = save_end + 7 + 4 + 4 * self.layer_offsets.len() as u64;
        let end = bytes.len() as u64;
        let sections = vec![
            section("header", 0, code_start),
            section("code", code_start, code_end),
            section("save", code_end, save_end),
            section("layer", save_end, layer_end),
            section("layer_data", layer_end, end),
        ];
        Ok(IrScript { ir_version: VERSION, format: FORMAT.to_owned(), format_version: format_version(&self.header), sections, instructions })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Script {
        let text = Text { message: 3, layers: 0, music: -1, sounds1: vec![1, 2], sounds2: vec![-1], effect: -1, save: 0 };
        let code = vec![
            Op::Assign { flags: 0x18, op: 0, dest: 5, lhs: 0, rhs: 7 },
            Op::Text(text.clone()),
            Op::Menu { mode: 1, choices: vec![4, 5], text },
            Op::JumpIf { when: false, flags: 2, cond: 5, target: 0x1C },
            Op::Title(b"abc".to_vec()),
            Op::Nop(vec![1, 2, 3]),
            Op::End,
        ];
        Script {
            header: "[SCR-Ver5.3]".into(),
            code: code.into_iter().map(|op| super::super::Instruction { offset: 0, op }).collect(),
            saves: vec![0x1C],
            layer_offsets: vec![0],
            layer_data: vec![0],
        }
    }

    #[test]
    fn spans_cover_code_and_sections_cover_file() {
        let sounds = SoundLayout { first: 2, second: 1 };
        let s = sample();
        let bytes = s.build(sounds).unwrap();
        let ir = s.to_ir(sounds).unwrap();
        assert_eq!(ir.format_version, 53);
        assert_eq!(ir.instructions.len(), s.code.len());
        let mut at = s.header.len() as u64 + 4;
        for (ins, src) in ir.instructions.iter().zip(&s.code) {
            assert_eq!(ins.span.offset, at);
            assert_eq!(ins.opcode.code, u32::from(src.op.opcode()));
            // 参数区间落在指令里，按顺序不重叠。
            let mut pos = at + 4;
            for a in &ins.args {
                assert!(a.span.offset >= pos && a.span.offset + a.span.size <= at + ins.span.size, "{a:?}");
                pos = a.span.offset + a.span.size;
            }
            at += ins.span.size;
        }
        let total: u64 = ir.sections.iter().map(|x| x.span.size).sum();
        assert_eq!(total, bytes.len() as u64);
        let joined: Vec<u8> = ir.sections.iter().flat_map(|x| x.raw.clone()).collect();
        assert_eq!(joined, bytes);
        assert_eq!(ir.instructions[0].opcode.operation, Operation::Storage(StorageOperation::Store));
        assert_eq!(ir.instructions[5].opcode.operation, Operation::Runtime(RuntimeOperation::NoOp));
        assert_eq!(format_version("[SCR-Ver5]"), 50);
    }
}
