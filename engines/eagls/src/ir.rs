//! EAGLS 脚本 → 通用脚本 IR（`vnab_core::ir`）。
//!
//! EAGLS 的 `.dat` 里是加密的解释器源文本，没有字节码。这里按引擎顶层分派的规则
//! 把正文切成语句，每条语句一条 IR 指令：
//!
//! | 开头 | 语句 | IR |
//! |---|---|---|
//! | `$` | 标签（到行尾） | `record`，参数 `label` |
//! | `/` `;` | 注释（到行尾） | `no_op`，参数 `text` |
//! | `~` | 回想记录的注释文（到行尾） | `append_text_history`，参数 `text` |
//! | `#` `!` | 说话人行（到行尾） | `configure_text`（variant `speaker`），参数 `text` |
//! | `&` | 正文 `&编号"……"` | `show_text`，参数 `text_id`、`text` |
//! | `:` `@` `_` | 赋值 `变量=逆波兰式`（到行尾） | `store`，参数 `destination`、`source`（表达式） |
//! | `\` | 下一句正文不等待 | `engine_call` |
//! | `%` | 结束这个脚本线程 | `halt` |
//! | `{` / `}N;` | 块嵌套 +1 / −1（循环时跳回） | `engine_call` |
//! | 其它 | 命令 `号(参数…)`、块头 `号,N(条件)` | 见 [`command_op`] |
//!
//! 字节区间是解密后资源里的偏移：标签表 `0..0xE10`、正文 `0xE10..`、结束符与种子在最后两个字节。
//! 语句之间只剩引擎跳过的空白（TAB、LF、CR、空格）。无法解析的行整行记成 `unknown`（边界是行尾，确定）。

use vnab_core::ir::{
    Arg, ArgName, Attribute, AudioOperation, BasicOperation, ControlFlowOperation, DataOperation, EffectOperation, ImageOperation, Instruction, Opcode,
    Operation, Qualifier, RuntimeOperation, Script as IrScript, Section, Span, StorageOperation, TextOperation, Token, VERSION, Value, VideoOperation,
};

use crate::script::{HEADER, Script};
use crate::text::{self, Codepage};
use crate::vm;

/// 命令号所在的命名空间。
const NS_COMMAND: &str = "eagls.command";
/// 不是命令的语句（标签、正文……）的命名空间；`code` 是开头那个字节。
const NS_SYNTAX: &str = "eagls.syntax";
/// 逆波兰式里的一项。
const NS_RPN: &str = "eagls.rpn";

fn span(at: usize, len: usize) -> Span {
    Span { offset: at as u64, size: len as u64 }
}

fn arg(name: ArgName, at: usize, len: usize, value: Value) -> Arg {
    Arg { name, native_name: None, span: span(at, len), value, attributes: Vec::new() }
}

fn opcode(operation: Operation, namespace: &str, code: u32, mnemonic: Option<String>) -> Opcode {
    Opcode { operation, variant: None, namespace: namespace.to_owned(), code, native_mnemonic: mnemonic }
}

/// 一条已验证的命令：IR 操作和各参数的名字（没有列出的位置是 `unknown[序号]`）。
struct Mapped {
    op: Operation,
    args: &'static [ArgName],
}

/// 命令号 → IR 操作。语义依据已核实的引擎命令表；
/// 引擎专属的命令（层、平面、窗口……）是 `engine_call`，引擎不认识的号是 `unknown`。
pub fn command_op(num: u32) -> (Operation, &'static [ArgName]) {
    use ArgName as A;
    let m = |op, args| Some(Mapped { op, args });
    let found = match num {
        0 => m(Operation::Image(ImageOperation::Load), &[A::Resource]),
        4 => m(Operation::Effect(EffectOperation::Transition), &[A::EffectId, A::Resource, A::Duration]),
        30 => m(Operation::Text(TextOperation::Wait), &[A::Flags]),
        40 => m(Operation::Runtime(RuntimeOperation::Save), &[]),
        41 => m(Operation::ControlFlow(ControlFlowOperation::Jump), &[A::Label, A::SourceFile]),
        42 => m(Operation::ControlFlow(ControlFlowOperation::Call), &[A::Label, A::SourceFile]),
        43 => m(Operation::ControlFlow(ControlFlowOperation::Return), &[]),
        46 => m(Operation::Runtime(RuntimeOperation::Wait), &[A::Duration]),
        50 => m(Operation::Storage(StorageOperation::Declare), &[A::Variable, A::ValueType]),
        51 => m(Operation::Storage(StorageOperation::Invalidate), &[A::Variable]),
        52 | 55 => m(Operation::Storage(StorageOperation::Store), &[A::Destination, A::Value]),
        56 => m(Operation::Basic(BasicOperation::Random), &[A::Destination, A::Maximum]),
        60 => m(Operation::Video(VideoOperation::Stop), &[A::Channel]),
        61 => m(Operation::Video(VideoOperation::Play), &[A::Channel, A::Resource, A::OffsetX, A::OffsetY, A::Width, A::Height, A::Volume]),
        71 => m(Operation::ControlFlow(ControlFlowOperation::AddChoice), &[A::Index, A::Text]),
        72 => m(Operation::ControlFlow(ControlFlowOperation::ShowChoices), &[A::Destination]),
        86 => m(Operation::Runtime(RuntimeOperation::Yield), &[A::Duration]),
        100 => m(Operation::Audio(AudioOperation::Play), &[A::Resource, A::Mode, A::Channel]),
        101 | 148 | 194 => m(Operation::Runtime(RuntimeOperation::NoOp), &[]),
        120..=123 => m(Operation::ControlFlow(ControlFlowOperation::Branch), &[]),
        124 | 125 => m(Operation::ControlFlow(ControlFlowOperation::Jump), &[]),
        144 | 196 => m(Operation::Runtime(RuntimeOperation::Save), &[]),
        _ if vm::command_name(num).is_some() => m(Operation::Runtime(RuntimeOperation::EngineCall), &[]),
        _ => None,
    };
    found.map_or((Operation::Unknown, &[][..]), |m| (m.op, m.args))
}

/// 命令的原生助记符：块头和 124 / 125 用引擎文档里的写法，其余用命令表的英文名，表里没有的写数字。
fn command_mnemonic(num: u32) -> String {
    match num {
        120 => "if".to_owned(),
        121 => "else".to_owned(),
        122 => "else_if".to_owned(),
        123 => "loop".to_owned(),
        124 => "break".to_owned(),
        125 => "continue".to_owned(),
        _ => vm::command_name(num).map_or_else(|| num.to_string(), str::to_owned),
    }
}

/// 正文里的一个位置往后到行尾（CR 或 LF 之前）。
fn eol(b: &[u8], from: usize) -> usize {
    from + b.get(from..).map_or(0, |r| r.iter().position(|&c| c == b'\r' || c == b'\n').unwrap_or(r.len()))
}

/// 从 `from`（`(` 之后）找配对的 `)`：引号里的不算，碰到行尾就停（与沙箱 [`vm`] 的读法一致）。返回 `)` 的位置或行尾。
fn close_paren(b: &[u8], from: usize) -> usize {
    let mut quoted = false;
    let mut i = from;
    while let Some(&c) = b.get(i) {
        match c {
            b'"' => quoted = !quoted,
            b')' if !quoted => return i,
            b'\r' | b'\n' if !quoted => return i,
            _ => {}
        }
        i += 1;
    }
    b.len()
}

/// 按最外层的逗号切开（引号、方括号里的不算）：每一段的 [起, 止)。空的 `s` 没有段。
fn split(b: &[u8], from: usize, to: usize) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    if from >= to {
        return out;
    }
    let (mut start, mut depth, mut quoted) = (from, 0i32, false);
    for i in from..to {
        match b.get(i) {
            Some(b'"') => quoted = !quoted,
            Some(b'[') if !quoted => depth += 1,
            Some(b']') if !quoted => depth -= 1,
            Some(b',') if !quoted && depth <= 0 => {
                out.push((start, i));
                start = i + 1;
            }
            _ => {}
        }
    }
    out.push((start, to));
    out
}

struct Builder<'a> {
    body: &'a [u8],
    cp: Codepage,
    out: Vec<Instruction>,
    /// 引擎会报错（“無効な文字列”、括号或引号到行尾没闭合）的地方：正文里的位置和说明。
    errors: Vec<(usize, String)>,
}

impl Builder<'_> {
    fn text(&self, from: usize, to: usize) -> String {
        text::decode(self.body.get(from..to).unwrap_or_default(), self.cp)
    }

    fn raw(&self, from: usize, to: usize) -> Vec<u8> {
        self.body.get(from..to).unwrap_or_default().to_vec()
    }

    /// 资源里的绝对偏移（正文在标签表之后）。
    fn at(pos: usize) -> usize {
        HEADER + pos
    }

    fn push(&mut self, from: usize, to: usize, opcode: Opcode, args: Vec<Arg>) {
        let id = self.out.len() as u64;
        self.out.push(Instruction { id, span: span(Self::at(from), to - from), source_line: None, opcode, args, attributes: Vec::new() });
    }

    /// 到行尾、带一个文字参数的语句（标签、注释、说话人……）。
    fn line(&mut self, from: usize, to: usize, op: Operation, variant: Option<Qualifier>, name: ArgName) {
        let byte = self.body.get(from).copied().unwrap_or(0);
        let mut opcode = opcode(op, NS_SYNTAX, u32::from(byte), Some((byte as char).to_string()));
        opcode.variant = variant;
        let value = Value::Text(self.text(from + 1, to));
        let args = vec![arg(name, Self::at(from + 1), to - from - 1, value)];
        self.push(from, to, opcode, args);
    }

    /// 只有一个字节的语句（`\` `%` `{`）。
    fn single(&mut self, at: usize, op: Operation) {
        let byte = self.body.get(at).copied().unwrap_or(0);
        self.push(at, at + 1, opcode(op, NS_SYNTAX, u32::from(byte), Some((byte as char).to_string())), Vec::new());
    }

    /// 一个参数（或逆波兰式里的一项）的值。
    fn operand(&self, from: usize, to: usize) -> Value {
        let raw = self.text(from, to);
        match vm::operand(&raw) {
            vm::Operand::Empty => Value::Nil,
            vm::Operand::Int(v) if raw.trim() == v.to_string() => Value::Integer(v),
            vm::Operand::Str(s) if raw.trim().len() >= 2 && raw.trim().ends_with('"') => Value::Text(s),
            vm::Operand::Var(_) => Value::Expression(vec![self.rpn_token(from, to)]),
            // `\`：用默认值。
            vm::Operand::Op('\\') => Value::Nil,
            // 写法不规整（前导零、引号没闭合……）：原样留着。
            _ => Value::Text(raw),
        }
    }

    /// 逆波兰式里的一项 → 表达式的 token。
    fn rpn_token(&self, from: usize, to: usize) -> Token {
        let raw = self.text(from, to);
        let item = vm::operand(&raw);
        let whole = |v: Value| vec![arg(ArgName::Value, Self::at(from), to - from, v)];
        let (operation, variant, args) = match item {
            vm::Operand::Int(v) => (Operation::Storage(StorageOperation::Push), Some(Qualifier::Integer), whole(Value::Integer(v))),
            vm::Operand::Str(s) => (Operation::Storage(StorageOperation::Push), Some(Qualifier::Text), whole(Value::Text(s))),
            vm::Operand::Var(v) => {
                let mut args = vec![arg(ArgName::Variable, Self::at(from), to - from, Value::Text(v.name))];
                if let Some(index) = v.index {
                    let text = match *index {
                        vm::Operand::Int(i) => Value::Integer(i),
                        other => Value::Text(format!("{other:?}")),
                    };
                    args.push(arg(ArgName::Index, Self::at(from), 0, text));
                }
                (Operation::Storage(StorageOperation::Load), Some(Qualifier::Variable), args)
            }
            vm::Operand::Op(c) => {
                let op = match c {
                    '+' => Operation::Basic(BasicOperation::Add),
                    '-' => Operation::Basic(BasicOperation::Subtract),
                    '*' => Operation::Basic(BasicOperation::Multiply),
                    '/' => Operation::Basic(BasicOperation::Divide),
                    '%' => Operation::Basic(BasicOperation::Remainder),
                    '=' => Operation::ControlFlow(ControlFlowOperation::Equal),
                    '!' => Operation::ControlFlow(ControlFlowOperation::NotEqual),
                    '>' => Operation::ControlFlow(ControlFlowOperation::Greater),
                    '<' => Operation::ControlFlow(ControlFlowOperation::Less),
                    '&' => Operation::ControlFlow(ControlFlowOperation::LogicalAnd),
                    '|' => Operation::ControlFlow(ControlFlowOperation::LogicalOr),
                    '^' => Operation::Basic(BasicOperation::BitAnd),
                    _ => Operation::Unknown,
                };
                (op, None, Vec::new())
            }
            vm::Operand::Empty => (Operation::Basic(BasicOperation::Evaluate), None, Vec::new()),
        };
        let mnemonic = raw.trim().to_owned();
        let mut opcode = opcode(operation, NS_RPN, 0, Some(mnemonic));
        opcode.variant = variant;
        Token { opcode, span: span(Self::at(from), to - from), args, raw: self.raw(from, to) }
    }

    /// 逆波兰式 `[from, to)` → 表达式。
    fn rpn(&self, from: usize, to: usize) -> Value {
        Value::Expression(split(self.body, from, to).into_iter().filter(|(a, b)| a < b).map(|(a, b)| self.rpn_token(a, b)).collect())
    }

    /// 命令的参数：前几个用命令表给的名字，其余 `unknown[序号]`。
    fn command_args(&self, from: usize, to: usize, names: &[ArgName]) -> Vec<Arg> {
        split(self.body, from, to)
            .into_iter()
            .enumerate()
            .map(|(k, (a, b))| {
                let name = names.get(k).copied().unwrap_or(ArgName::Unknown(k as u64));
                let mut out = arg(name, Self::at(a), b - a, self.operand(a, b));
                if self.text(a, b).trim() == "\\" {
                    out.attributes.push(Attribute { name: "default".to_owned(), value: 1 });
                }
                out
            })
            .collect()
    }

    /// 命令、块头：开头 `i`，返回语句结束的位置。
    fn command(&mut self, i: usize) -> usize {
        let b = self.body;
        // 引擎读到 `(`、CR、`{`、`,` 之一为止，按 atoi 得命令号（LF 一样算行尾）。
        let end = i + b.get(i..).map_or(0, |r| r.iter().position(|c| matches!(c, b'(' | b'\r' | b'\n' | b'{' | b',')).unwrap_or(r.len()));
        let name = self.text(i, end);
        let num: Option<u32> = name.parse().ok().filter(|_| !name.is_empty() && name.bytes().all(|c| c.is_ascii_digit()));
        match (b.get(end), num) {
            (Some(b'('), Some(num)) => {
                let close = close_paren(b, end + 1);
                let stop = if b.get(close) == Some(&b')') {
                    close + 1
                } else {
                    self.errors.push((i, tr!("命令的 ( 到行尾没有闭合", "the command's ( is not closed before the end of the line").to_owned()));
                    close
                };
                let (op, names) = command_op(num);
                let args = self.command_args(end + 1, close, names);
                self.push(i, stop, opcode(op, NS_COMMAND, num, Some(command_mnemonic(num))), args);
                stop
            }
            (Some(b','), Some(num)) => {
                // 块头：号,块号 或 号,块号(条件)；后面的 `{` 是下一条语句。
                let mut k = end + 1;
                while b.get(k).is_some_and(u8::is_ascii_digit) {
                    k += 1;
                }
                let mut args = vec![arg(ArgName::LabelId, Self::at(end + 1), k - end - 1, self.operand(end + 1, k))];
                let mut stop = k;
                if b.get(k) == Some(&b'(') {
                    let close = close_paren(b, k + 1);
                    args.push(arg(ArgName::Condition, Self::at(k + 1), close.saturating_sub(k + 1), self.rpn(k + 1, close)));
                    stop = if b.get(close) == Some(&b')') {
                        close + 1
                    } else {
                        self.errors.push((i, tr!("条件的 ( 到行尾没有闭合", "the condition's ( is not closed before the end of the line").to_owned()));
                        close
                    };
                }
                let (op, _) = command_op(num);
                self.push(i, stop, opcode(op, NS_COMMAND, num, Some(command_mnemonic(num))), args);
                stop
            }
            _ => {
                // 引擎在这里报“無効な文字列”：整行原样记成 unknown。
                let stop = eol(b, i).max(i + 1);
                self.errors.push((i, tr!("引擎无法解析这一行（会报“無効な文字列”）", "the engine cannot read this line (it reports 無効な文字列)").to_owned()));
                let value = Value::Bytes(self.raw(i, stop));
                self.push(
                    i,
                    stop,
                    opcode(Operation::Unknown, NS_SYNTAX, u32::from(b.get(i).copied().unwrap_or(0)), None),
                    vec![arg(ArgName::Unknown(0), Self::at(i), stop - i, value)],
                );
                stop
            }
        }
    }

    fn run(&mut self) {
        let b = self.body;
        let mut i = 0;
        while let Some(&c) = b.get(i) {
            i = match c {
                b'\t' | b'\n' | b'\r' | b' ' => i + 1,
                b'$' => {
                    let end = eol(b, i);
                    self.line(i, end, Operation::Data(DataOperation::Record), None, ArgName::Label);
                    end
                }
                b'/' | b';' => {
                    let end = eol(b, i);
                    self.line(i, end, Operation::Runtime(RuntimeOperation::NoOp), None, ArgName::Text);
                    end
                }
                b'~' => {
                    let end = eol(b, i);
                    self.line(i, end, Operation::Text(TextOperation::AppendHistory), None, ArgName::Text);
                    end
                }
                b'#' | b'!' => {
                    let end = eol(b, i);
                    self.line(i, end, Operation::Text(TextOperation::Configure), Some(Qualifier::Speaker), ArgName::Text);
                    end
                }
                b'&' => self.message(i),
                b':' | b'@' | b'_' => self.assign(i),
                b'\\' => {
                    self.single(i, Operation::Runtime(RuntimeOperation::EngineCall));
                    i + 1
                }
                b'%' => {
                    self.single(i, Operation::ControlFlow(ControlFlowOperation::Halt));
                    i + 1
                }
                b'{' => {
                    self.single(i, Operation::Runtime(RuntimeOperation::EngineCall));
                    i + 1
                }
                b'}' => self.close(i),
                _ => self.command(i),
            };
        }
    }

    /// `&编号"……"`。
    fn message(&mut self, i: usize) -> usize {
        let b = self.body;
        let mut j = i + 1;
        while b.get(j).is_some_and(u8::is_ascii_digit) {
            j += 1;
        }
        let mut args = Vec::new();
        if j > i + 1 {
            args.push(arg(ArgName::TextId, Self::at(i + 1), j - i - 1, self.operand(i + 1, j)));
        }
        let mut stop = j;
        // 正文用 `"` 或 `'` 括起来（到同一个引号为止）；用的哪个记在属性 `quote` 里。
        if let Some(&q) = b.get(j).filter(|q| matches!(q, b'"' | b'\x27')) {
            let close = b.get(j + 1..).and_then(|r| r.iter().position(|&c| c == q)).map_or(b.len(), |p| j + 1 + p);
            if close >= b.len() {
                self.errors.push((i, tr!("正文的引号到脚本末尾都没有闭合", "the text's quote is never closed").to_owned()));
            }
            let mut text = arg(ArgName::Text, Self::at(j + 1), close - j - 1, Value::Text(self.text(j + 1, close)));
            text.attributes.push(Attribute { name: "quote".to_owned(), value: u64::from(q) });
            args.push(text);
            stop = (close + 1).min(b.len());
        }
        let stop = stop.max(i + 1);
        self.push(i, stop, opcode(Operation::Text(TextOperation::Show), NS_SYNTAX, u32::from(b'&'), Some("&".to_owned())), args);
        stop
    }

    /// `}N;`：读掉后面直到 `;` 或行尾的内容。
    fn close(&mut self, i: usize) -> usize {
        let b = self.body;
        let end = eol(b, i);
        let semi = b.get(i..end).and_then(|r| r.iter().position(|&c| c == b';')).map(|p| i + p);
        let stop = semi.map_or(end, |p| p + 1);
        let digits = semi.unwrap_or(end);
        let args = vec![arg(ArgName::LabelId, Self::at(i + 1), digits - i - 1, self.operand(i + 1, digits))];
        self.push(i, stop.max(i + 1), opcode(Operation::Runtime(RuntimeOperation::EngineCall), NS_SYNTAX, u32::from(b'}'), Some("}".to_owned())), args);
        stop.max(i + 1)
    }

    /// `变量=逆波兰式`（到行尾）。没有 `=` 的整行记成 unknown。
    fn assign(&mut self, i: usize) -> usize {
        let b = self.body;
        let end = eol(b, i);
        let Some(eq) = b.get(i..end).and_then(|r| r.iter().position(|&c| c == b'=')).map(|p| i + p) else {
            self.errors
                .push((i, tr!("变量开头的一行没有 =（引擎无法解析）", "a line starting with a variable has no = (the engine cannot read it)").to_owned()));
            let value = Value::Bytes(self.raw(i, end));
            self.push(
                i,
                end,
                opcode(Operation::Unknown, NS_SYNTAX, u32::from(b.get(i).copied().unwrap_or(0)), None),
                vec![arg(ArgName::Unknown(0), Self::at(i), end - i, value)],
            );
            return end.max(i + 1);
        };
        let dest = Value::Expression(vec![self.rpn_token(i, eq)]);
        let args = vec![arg(ArgName::Destination, Self::at(i), eq - i, dest), arg(ArgName::Source, Self::at(eq + 1), end - eq - 1, self.rpn(eq + 1, end))];
        let mut opcode = opcode(Operation::Storage(StorageOperation::Store), NS_SYNTAX, u32::from(b'='), Some("=".to_owned()));
        opcode.variant = Some(Qualifier::Assign);
        self.push(i, end, opcode, args);
        end
    }
}

/// 正文按引擎顶层分派切出的语句：(开头的字节, 区间)。无法解析的行也是一条（整行）。
pub fn statement_spans(body: &[u8]) -> Vec<(u8, std::ops::Range<usize>)> {
    let mut b = Builder { body, cp: Codepage::Cp932, out: Vec::new(), errors: Vec::new() };
    b.run();
    b.out
        .iter()
        .map(|i| {
            let from = i.span.offset as usize - HEADER;
            (body.get(from).copied().unwrap_or(0), from..from + i.span.size as usize)
        })
        .collect()
}

impl Script {
    /// 无损转换成通用脚本 IR：三个节（标签表、正文、结束符与种子），正文里每条语句一条指令，文字按 `cp` 解码。
    /// 引擎无法解析的语句（会报“無効な文字列”、括号或引号没闭合）报错，列出位置。
    pub fn to_ir_with(&self, cp: Codepage) -> anyhow::Result<IrScript> {
        let labels = match &self.labels {
            Some(t) => t.clone(),
            None => crate::script::label_table(&self.body)?,
        };
        let sections = vec![
            Section { name: "labels".to_owned(), span: span(0, HEADER), raw: labels },
            Section { name: "body".to_owned(), span: span(HEADER, self.body.len()), raw: self.body.clone() },
            Section { name: "tail".to_owned(), span: span(HEADER + self.body.len(), 2), raw: self.tail.to_vec() },
        ];
        let mut b = Builder { body: &self.body, cp, out: Vec::new(), errors: Vec::new() };
        b.run();
        if !b.errors.is_empty() {
            let list: Vec<String> = b.errors.iter().take(5).map(|(at, why)| format!("0x{:X}: {why}", HEADER + at)).collect();
            anyhow::bail!(
                "{}",
                trf!("{}引擎无法解析：{}", "{} the engine cannot read: {}", crate::cmd::counted(b.errors.len(), "处", "places"), list.join("; "))
            );
        }
        Ok(IrScript { ir_version: VERSION, format: "eagls.dat".to_owned(), format_version: 1, sections, instructions: b.out })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ir(body: &[u8]) -> IrScript {
        Script { body: body.to_vec(), tail: [0, 0], labels: None }.to_ir_with(Codepage::Cp932).unwrap()
    }

    /// 语句之间只剩空白；每条语句的区间落在正文里、互不重叠、按顺序。
    fn covered(body: &[u8], s: &IrScript) {
        let mut at = HEADER;
        for ins in &s.instructions {
            let from = ins.span.offset as usize;
            assert!(from >= at, "{ins:?}");
            assert!(body[at - HEADER..from - HEADER].iter().all(|c| matches!(c, b'\t' | b'\n' | b'\r' | b' ')), "{:?}", &body[at - HEADER..from - HEADER]);
            at = from + ins.span.size as usize;
        }
        assert!(body[at - HEADER..].iter().all(|c| matches!(c, b'\t' | b'\n' | b'\r' | b' ')));
    }

    #[test]
    fn statements_map_to_operations() {
        let body = b"$start\n; note\r\n#\x88\xa2,3=w0001\r\n52(\"_CCName\",\"cha02\")42(\"Start\",\"02DrawFc.dat\")\r\n_a=_a,1,+,\r\n120,0(_a,1,=,){\r\n&12\"\x82\xa0\"\r\n}0;\r\n100(\"bgm\",\\,1,0,0)\\%\r\n999(1)\r\n";
        let s = ir(body);
        covered(body, &s);
        let names: Vec<String> = s.instructions.iter().map(|i| i.opcode.display_name().into_owned()).collect();
        assert_eq!(
            names,
            [
                "record",
                "no_op",
                "configure_text",
                "store",
                "call",
                "store",
                "branch",
                "engine_call",
                "show_text",
                "engine_call",
                "play_audio",
                "engine_call",
                "halt",
                "unknown"
            ]
        );
        let call = &s.instructions[4];
        assert_eq!((call.opcode.code, call.opcode.native_mnemonic.as_deref()), (42, Some("call_script")));
        assert_eq!(call.args[0].name, ArgName::Label);
        assert!(matches!(&call.args[1].value, Value::Text(t) if t == "02DrawFc.dat"));
        let text = &s.instructions[8];
        assert!(matches!(&text.args[1].value, Value::Text(t) if t == "あ"));
        assert!(matches!(text.args[0].value, Value::Integer(12)));
        let Value::Expression(tokens) = &s.instructions[5].args[1].value else { panic!() };
        assert_eq!(tokens.iter().map(|t| t.opcode.operation.name()).collect::<Vec<_>>(), ["load", "push", "add"]);
        let sound = &s.instructions[10];
        assert!(sound.args[1].attributes.iter().any(|a| a.name == "default"));
        assert_eq!(sound.args[3].name, ArgName::Unknown(3));
        assert_eq!(s.sections.iter().map(|x| x.span.size).sum::<u64>(), (HEADER + body.len() + 2) as u64);
        // 引擎无法解析的行、没闭合的括号、没闭合的正文、没有 = 的赋值：报错。
        for bad in [&b"zz\r\n"[..], b"52(\"a\",1\r\n", b"&1\"abc", b"_a\r\n"] {
            assert!(Script { body: bad.to_vec(), tail: [0, 0], labels: None }.to_ir_with(Codepage::Cp932).is_err(), "{bad:?}");
        }
    }
}

#[cfg(test)]
#[path = "../test/samples_ir.rs"]
mod sample_tests;
