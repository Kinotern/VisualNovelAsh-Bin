//! 脚本 → 通用脚本 IR（`vnab_core::ir`）：KAG 剧本一个标签、一段文字一条；SCN 一个 `lines` 项一条；TJS2 一条字节码一条。
//!
//! 共享操作只用意思明确的（KAG 的标准标签、KAGEX 的 `wait` 等），其余是 `engine_call`（原名在 `native_mnemonic`）；
//! TJS2 是自己的指令集（`native`）。

use std::collections::HashMap;

use anyhow::{Context, Result, bail};
use vnab_core::ir::{
    Arg, ArgName, Attribute, AudioOperation, ControlFlowOperation, DataOperation, EffectOperation, ImageOperation, Instruction, Opcode, Operation,
    RuntimeOperation, Script, Section, Span, TextOperation, VERSION, Value, VideoOperation,
};

use crate::kag::World;
use crate::ks::{self, Item};
use crate::psb;
use crate::tjs2::{self, Operand};

fn span(at: usize, len: usize) -> Span {
    Span { offset: at as u64, size: len as u64 }
}

fn opcode(operation: Operation, namespace: &str, code: u32, mnemonic: Option<&str>) -> Opcode {
    Opcode { operation, variant: None, namespace: namespace.to_owned(), code, native_mnemonic: mnemonic.map(str::to_owned) }
}

fn arg(name: ArgName, at: Span, value: Value) -> Arg {
    Arg { name, native_name: None, span: at, value, attributes: Vec::new() }
}

fn named(name: ArgName, native: &str, at: Span, value: Value) -> Arg {
    Arg { native_name: Some(native.to_owned()), ..arg(name, at, value) }
}

fn attribute(name: &str, value: u64) -> Attribute {
    Attribute { name: name.to_owned(), value }
}

/// KAG 的标签 → 共享操作（KAG3、KAGEX 的标准标签；宏是 `engine_call`）。
pub fn tag_operation(name: &str) -> Operation {
    use ControlFlowOperation as C;
    match name.to_lowercase().as_str() {
        "jump" | "next" => Operation::ControlFlow(C::Jump),
        "call" => Operation::ControlFlow(C::Call),
        "return" => Operation::ControlFlow(C::Return),
        "s" => Operation::ControlFlow(C::Halt),
        "if" | "elsif" | "ignore" => Operation::ControlFlow(C::Branch),
        "link" | "button" | "seladd" => Operation::ControlFlow(C::AddChoice),
        "select" => Operation::ControlFlow(C::ShowChoices),
        "l" | "p" | "waitclick" => Operation::Text(TextOperation::Wait),
        "r" => Operation::Text(TextOperation::LineBreak),
        "cm" | "ct" | "er" => Operation::Text(TextOperation::Clear),
        "wait" => Operation::Runtime(RuntimeOperation::Wait),
        "playbgm" | "fadeinbgm" | "xchgbgm" | "playse" | "fadeinse" | "playvoice" => Operation::Audio(AudioOperation::Play),
        "stopbgm" | "fadeoutbgm" | "stopse" | "fadeoutse" | "stopvoice" => Operation::Audio(AudioOperation::Stop),
        "wb" | "ws" | "wl" | "wf" | "wq" => Operation::Audio(AudioOperation::Wait),
        "image" | "img" => Operation::Image(ImageOperation::Load),
        "freeimage" => Operation::Image(ImageOperation::Clear),
        "trans" => Operation::Effect(EffectOperation::Transition),
        "quake" => Operation::Effect(EffectOperation::Shake),
        "playvideo" | "openvideo" => Operation::Video(VideoOperation::Play),
        "stopvideo" => Operation::Video(VideoOperation::Stop),
        _ => Operation::Runtime(RuntimeOperation::EngineCall),
    }
}

/// 标签的参数 → 名字（KAG 属性名不分大小写）。
fn tag_argument(key: &str, n: usize) -> ArgName {
    match key.to_ascii_lowercase().as_str() {
        "storage" | "file" => ArgName::Resource,
        "target" => ArgName::Target,
        "time" => ArgName::Duration,
        // `cond` 是执行不执行的条件，`exp` 是要执行的式子（KAG 的 eval、emb 等）。
        "cond" => ArgName::Condition,
        "exp" => ArgName::Code,
        "layer" => ArgName::Layer,
        "buf" => ArgName::Channel,
        "volume" => ArgName::Volume,
        "left" => ArgName::OffsetX,
        "top" => ArgName::OffsetY,
        "opacity" => ArgName::Opacity,
        "text" => ArgName::Text,
        _ => ArgName::Unknown(n as u64),
    }
}

/// KAG 剧本；位置是解码成 UTF-8 之后的字节位置。游戏自己定义了的标签（宏、标签处理函数）是 `engine_call`。
pub fn kag(text: &str, world: &World) -> Script {
    let mut instructions = Vec::new();
    let mut line = 1u32;
    let mut counted = 0;
    for (id, (range, item)) in ks::items(text).into_iter().enumerate() {
        line += u32::try_from(text.get(counted..range.start).unwrap_or_default().matches('\n').count()).unwrap_or(0);
        counted = range.start;
        let at = span(range.start, range.len());
        let (opcode, args) = match item {
            Item::Comment(t) => {
                (opcode(Operation::Data(DataOperation::Record), "krkr.kag", 0, Some(";")), vec![arg(ArgName::Data, at, Value::Text(t.to_owned()))])
            }
            Item::Label { name, title } => {
                let mut args = vec![arg(ArgName::Label, at, Value::Text(name.to_owned()))];
                args.extend(title.map(|t| arg(ArgName::Title, at, Value::Text(t.to_owned()))));
                (opcode(Operation::Data(DataOperation::Record), "krkr.kag", 1, Some("*")), args)
            }
            Item::Tag { name, args } => {
                let list = args.iter().enumerate().map(|(n, (k, v))| named(tag_argument(k, n), k, at, Value::Text((*v).to_owned())));
                let op = if world.defines(name) { Operation::Runtime(RuntimeOperation::EngineCall) } else { tag_operation(name) };
                (opcode(op, "krkr.kag", 2, Some(name)), list.collect())
            }
            Item::Text(t) => (opcode(Operation::Text(TextOperation::Show), "krkr.kag", 3, None), vec![arg(ArgName::Text, at, Value::Text(t.to_owned()))]),
            Item::Script(t) => {
                let op = Operation::Runtime(RuntimeOperation::EngineCall);
                (opcode(op, "krkr.kag", 4, Some("iscript")), vec![arg(ArgName::Code, at, Value::Text(t.to_owned()))])
            }
        };
        instructions.push(Instruction { id: id as u64, span: at, source_line: Some(line), opcode, args, attributes: Vec::new() });
    }
    let sections = vec![Section { name: "text".to_owned(), span: span(0, text.len()), raw: text.as_bytes().to_vec() }];
    Script { ir_version: VERSION, format: "krkr.kag".to_owned(), format_version: 3, sections, instructions }
}

/// TJS2 字节码。
pub fn tjs2(bytes: &[u8]) -> Result<Script> {
    let units = tjs2::units(bytes)?;
    // (对象, 位置) → 指令编号，跳转目标用。
    let ids: HashMap<(usize, usize), u64> = units.iter().flat_map(|u| &u.rows).enumerate().map(|(n, r)| ((r.object, r.at), n as u64)).collect();
    let mut instructions = Vec::new();
    for row in units.iter().flat_map(|u| &u.rows) {
        let at = span(row.offset, row.len * 2);
        let args = row.operands.iter().enumerate().map(|(n, o)| {
            let (name, value) = match o {
                Operand::Register(r) => (ArgName::Register, Value::Integer(i64::from(*r))),
                Operand::Number(v) => (ArgName::Count, Value::Integer(i64::from(*v))),
                Operand::Constant(c) => (ArgName::Constant(n as u64), Value::Text(c.clone())),
                Operand::Target(t) => (ArgName::Target, ids.get(&(row.object, *t)).map_or(Value::Unsigned(*t as u64), |i| Value::InstructionTarget(*i))),
                Operand::Arguments(a) => (ArgName::Arguments, Value::Text(a.clone())),
            };
            arg(name, at, value)
        });
        let args: Vec<Arg> = args.collect();
        let operation = if row.mnemonic.is_some() { Operation::Native } else { Operation::Unknown };
        instructions.push(Instruction {
            id: instructions.len() as u64,
            span: at,
            source_line: row.source.and_then(|s| u32::try_from(s).ok()),
            opcode: opcode(operation, "krkr.tjs2", u32::from(row.code as u16), row.mnemonic),
            args,
            attributes: vec![attribute("object", row.object as u64), attribute("word", row.at as u64)],
        });
    }
    let sections = vec![Section { name: "file".to_owned(), span: span(0, bytes.len()), raw: bytes.to_vec() }];
    Ok(Script { ir_version: VERSION, format: "krkr.tjs2".to_owned(), format_version: 100, sections, instructions })
}

/// PSB 的值 → IR 的值；复合的写成文本形式。
fn value(v: &psb::Value) -> Value {
    match v {
        v if v.is_nil() => Value::Nil,
        psb::Value::Bool(b) => Value::Boolean(*b),
        psb::Value::Int(n, _) => Value::Integer(*n),
        psb::Value::Str(s) => Value::Text(s.clone()),
        v => Value::Text(compact(v)),
    }
}

/// 一行的文本形式。
pub fn compact(v: &psb::Value) -> String {
    let t = v.to_text();
    // 字串里的换行写成转义，所以换行都是排版。
    let mut out = String::with_capacity(t.len() / 2);
    for l in t.lines().map(str::trim) {
        if !out.is_empty() {
            let glued = out.ends_with(['[', '{']) || l.starts_with([']', '}']);
            out.push_str(if glued { " " } else { ", " });
        }
        out.push_str(l);
    }
    out
}

/// KAGEX 的命令 → 共享操作。
fn scn_operation(name: &str) -> Operation {
    match name {
        "envupdate" => Operation::Image(ImageOperation::Configure),
        n => tag_operation(n),
    }
}

/// SCN 剧本。状态快照（`[行号, {…}, …]`）只记位置，完整内容在原文件里（移植数据包的 `ext/krkr/scn`）。
pub fn scn(p: &psb::Psb) -> Result<Script> {
    use psb::Value as V;
    let none = span(0, 0);
    let mut out: Vec<Instruction> = Vec::new();
    let mut put = |op: Opcode, line: Option<i64>, path: String, mut args: Vec<Arg>| {
        args.push(arg(ArgName::Path, none, Value::Text(path)));
        let id = out.len() as u64;
        out.push(Instruction { id, span: none, source_line: line.and_then(|l| u32::try_from(l).ok()), opcode: op, args, attributes: Vec::new() });
    };
    let list = |v: &V, key: &str| v.get(key).and_then(V::list).unwrap_or_default().to_vec();
    for (s, scene) in p.get("scenes").and_then(V::list).unwrap_or_default().iter().enumerate() {
        let first = scene.get("firstLine").and_then(V::as_int);
        let head = scene.dict().unwrap_or_default().iter();
        let head = head.filter(|(k, _)| !matches!(k.as_str(), "lines" | "texts" | "selects" | "nexts" | "preevals" | "postevals"));
        let args = head.enumerate().map(|(n, (k, v))| {
            let name = match k.as_str() {
                "label" => ArgName::Label,
                "title" => ArgName::Title,
                _ => ArgName::Unknown(n as u64),
            };
            named(name, k, none, value(v))
        });
        put(opcode(Operation::Data(DataOperation::Record), "krkr.scn", 0, Some("scene")), first, format!("scenes[{s}]"), args.collect());
        let call = |key: &str| opcode(Operation::Runtime(RuntimeOperation::EngineCall), "krkr.scn", 1, Some(key));
        for (n, v) in list(scene, "preevals").iter().enumerate() {
            put(call("preevals"), first, format!("scenes[{s}].preevals[{n}]"), vec![arg(ArgName::Code, none, value(v))]);
        }
        let texts = scene.get("texts").and_then(V::list).unwrap_or_default();
        for (n, l) in scene.get("lines").and_then(V::list).unwrap_or_default().iter().enumerate() {
            let path = format!("scenes[{s}].lines[{n}]");
            match l {
                V::Int(k, _) => {
                    // 从 1 数的正文编号。
                    let text = usize::try_from(*k - 1).ok().and_then(|i| texts.get(i)).and_then(V::list);
                    let text = text.with_context(|| trf!("{path}：没有第 {k} 条正文", "{path}: there is no text {k}"))?;
                    let mut args = vec![arg(ArgName::MessageIndex, none, Value::Integer(*k))];
                    for (m, v) in text.iter().take(3).enumerate() {
                        args.push(arg(if m == 0 { ArgName::Name } else { ArgName::ValueAt(m as u64) }, none, value(v)));
                    }
                    put(opcode(Operation::Text(TextOperation::Show), "krkr.scn", 2, None), None, path, args);
                }
                V::Str(t) => {
                    let args = vec![arg(ArgName::Name, none, Value::Text(t.clone()))];
                    put(opcode(Operation::Data(DataOperation::Record), "krkr.scn", 3, Some("mark")), None, path, args);
                }
                V::List(c) => match c.first() {
                    Some(V::Str(name)) => {
                        let mut args = Vec::new();
                        for (m, pair) in c.get(1..).unwrap_or_default().chunks(2).enumerate() {
                            match pair {
                                [V::Str(k), v] => args.push(named(tag_argument(k, m), k, none, value(v))),
                                other => args.extend(other.iter().map(|v| arg(ArgName::ValueAt(m as u64), none, value(v)))),
                            }
                        }
                        put(opcode(scn_operation(name), "krkr.scn", 4, Some(name)), None, path, args);
                    }
                    Some(line) => {
                        let op = opcode(Operation::Data(DataOperation::Record), "krkr.scn", 5, Some("state"));
                        put(op, line.as_int().and_then(|l| Some(first? + l)), path, Vec::new());
                    }
                    None => bail!("{}", trf!("{path}：空的命令", "{path}: empty command")),
                },
                other => put(opcode(Operation::Unknown, "krkr.scn", 6, None), None, path, vec![arg(ArgName::Data, none, value(other))]),
            }
        }
        for (n, v) in list(scene, "postevals").iter().enumerate() {
            put(call("postevals"), None, format!("scenes[{s}].postevals[{n}]"), vec![arg(ArgName::Code, none, value(v))]);
        }
        for (key, op) in [("selects", ControlFlowOperation::AddChoice), ("nexts", ControlFlowOperation::Jump)] {
            for (n, v) in list(scene, key).iter().enumerate() {
                let args = v.dict().unwrap_or_default().iter().enumerate().map(|(m, (k, v))| named(tag_argument(k, m), k, none, value(v)));
                let op = if key == "nexts" && v.get("eval").is_some() { ControlFlowOperation::Branch } else { op };
                put(opcode(Operation::ControlFlow(op), "krkr.scn", 7, Some(key)), None, format!("scenes[{s}].{key}[{n}]"), args.collect());
            }
        }
    }
    Ok(Script { ir_version: VERSION, format: "krkr.scn".to_owned(), format_version: u32::from(p.version), sections: Vec::new(), instructions: out })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::psb::{Psb, Value as V};

    #[test]
    fn kag_items_map_to_operations() {
        let text = "; 説明\r\n*start|始まり\r\n@jump storage=\"b.ks\" target=*x\r\n\t[綾]「こん[r]にちは」[l]\r\n@iscript\r\nf.a = 1;\r\n@endscript\r\n[quake time=100]\r\n";
        let s = kag(text, &World::default());
        let names: Vec<String> = s.instructions.iter().map(|i| i.opcode.operation.name().to_owned()).collect();
        assert_eq!(
            names,
            [
                "record",
                "record",
                "jump",
                "engine_call",
                "show_text",
                "text_line_break",
                "show_text",
                "wait_text",
                "engine_call",
                "engine_call",
                "engine_call",
                "shake"
            ]
        );
        // 位置都对得上原文。
        assert!(s.instructions.iter().all(|i| text.get(i.span.offset as usize..(i.span.offset + i.span.size) as usize).is_some()));
        assert_eq!(s.instructions.iter().map(|i| i.source_line.unwrap()).collect::<Vec<_>>()[..4], [1, 2, 3, 4]);
        assert!(matches!(&s.instructions[9].args[0].value, Value::Text(t) if t == "f.a = 1;\r\n"));
        assert!(toml::to_string(&s).is_ok());
    }

    #[test]
    fn scn_lines_map_to_operations() {
        let d = |l: &[(&str, V)]| V::Dict(l.iter().map(|(k, v)| ((*k).to_owned(), v.clone())).collect());
        let scene = d(&[
            ("label", V::str("*a")),
            ("title", V::str("題")),
            ("firstLine", V::int(10)),
            ("preevals", V::List(vec![V::List(vec![V::str("f.a"), V::str("1")])])),
            (
                "lines",
                V::List(vec![V::List(vec![V::int(1), V::Null]), V::List(vec![V::str("wait"), V::str("time"), V::str("500")]), V::int(1), V::str("cg_x")]),
            ),
            ("texts", V::List(vec![V::List(vec![V::str("綾"), V::Null, V::str("こんにちは")])])),
            ("nexts", V::List(vec![d(&[("storage", V::str("b.ks")), ("eval", V::str("f.a==1"))])])),
        ]);
        let p = Psb::new(3, d(&[("scenes", V::List(vec![scene]))]));
        let s = scn(&p).unwrap();
        let names: Vec<String> = s.instructions.iter().map(|i| i.opcode.operation.name().to_owned()).collect();
        assert_eq!(names, ["record", "engine_call", "record", "wait", "show_text", "record", "branch"]);
        assert_eq!(s.instructions[2].source_line, Some(11));
        assert!(s.instructions[4].args.iter().any(|a| matches!(&a.value, Value::Text(t) if t == "こんにちは")));
        assert!(toml::to_string(&s).is_ok());
        assert_eq!(compact(&d(&[("a", V::List(vec![V::int(1), V::str("x\ny")]))])), "{ a: [1, \"x\\ny\"] }");
        assert_eq!(tag_argument("STORAGE", 0), ArgName::Resource);
        assert_eq!(tag_argument("Opacity", 1), ArgName::Opacity);
    }

    #[test]
    fn tjs2_instructions() {
        let text = ".tjs2 100\n.top @0\n\ntoplevel @0 \"a.tjs\" frame=2\n    12  const %1, \"data\"\n        calld %0, %-2.\"addPath\"(%1)\n        jf L12\n        inc %1\nL12:\n        srv %0\n        ret\n";
        let b = tjs2::assemble(text).unwrap_or_else(|e| panic!("{e:#}"));
        let s = super::tjs2(&b).unwrap();
        let names: Vec<&str> = s.instructions.iter().filter_map(|i| i.opcode.native_mnemonic.as_deref()).collect();
        assert_eq!(names, ["const", "calld", "jf", "inc", "srv", "ret"]);
        assert!(matches!(s.instructions[2].args[0].value, Value::InstructionTarget(4)));
        assert_eq!(s.instructions[0].source_line, Some(12));
        // 位置指的就是那条指令。
        for i in &s.instructions {
            let at = i.span.offset as usize;
            assert_eq!(u32::from(u16::from_le_bytes([b[at], b[at + 1]])), i.opcode.code);
        }
    }
}
