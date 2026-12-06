//! 共享无损脚本数据模型与 JSON 导出。
use super::{ArgName, Operation, Qualifier};
use serde::Serialize;

/// IR v5 共享统一文档封装结构；已记录的原生 VM 保留其自身的
/// 操作码与参数词表。
pub const VERSION: u32 = 5;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct Span {
    pub offset: u64,
    pub size: u64,
}

#[derive(Clone, Debug, Serialize)]
pub struct Section {
    pub name: String,
    pub span: Span,
    /// 解码后的源字节，完整保留填充字节与 VM 未使用的字段。
    pub raw: Vec<u8>,
}

#[derive(Clone, Debug, Serialize)]
pub struct Attribute {
    pub name: String,
    pub value: u64,
}

#[derive(Clone, Debug, Serialize)]
pub struct Opcode {
    /// 供消费端与反汇编使用的引擎无关操作码。
    #[serde(flatten)]
    pub operation: Operation,
    /// 共享语义限定符（如 integer/text、logical/arithmetic 等）。
    /// 通用脚本 IR 操作；此处绝不存放引擎原生操作码名。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub variant: Option<Qualifier>,
    pub namespace: String,
    pub code: u32,
    /// 引擎提供的精确助记符（若存在）。共享操作不可替代该名称、命名空间或数字操作码。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub native_mnemonic: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
#[non_exhaustive]
#[serde(tag = "kind", content = "value", rename_all = "snake_case")]
pub enum Value {
    Nil,
    Boolean(bool),
    Integer(i64),
    Unsigned(u64),
    /// 保留完整 IEEE 754 位模式（含 NaN 负载与负零）。
    Float64Bits(u64),
    Float32Bits(u32),
    Text(String),
    Bytes(Vec<u8>),
    /// 当前已解码资源内的绝对字节偏移（非指令序号）。
    CodeAddress(u64),
    /// 当前已解码资源内所引用数据的绝对字节偏移。
    DataAddress(u64),
    InstructionTarget(u64),
    ResourceInstructionTarget {
        resource: String,
        instruction: u64,
        symbol: String,
    },
    Expression(Vec<Token>),
    Group(Vec<Arg>),
}

#[derive(Clone, Debug, Serialize)]
pub struct Token {
    pub opcode: Opcode,
    pub span: Span,
    pub args: Vec<Arg>,
    pub raw: Vec<u8>,
}

#[derive(Clone, Debug, Serialize)]
pub struct Arg {
    #[serde(flatten)]
    pub name: ArgName,
    /// 伴随定义中的原始字段名（包括空名称）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub native_name: Option<String>,
    pub span: Span,
    pub value: Value,
    pub attributes: Vec<Attribute>,
}

#[derive(Clone, Debug, Serialize)]
pub struct Instruction {
    pub id: u64,
    pub span: Span,
    pub source_line: Option<u32>,
    pub opcode: Opcode,
    pub args: Vec<Arg>,
    pub attributes: Vec<Attribute>,
}

#[derive(Clone, Debug, Serialize)]
pub struct Script {
    pub ir_version: u32,
    pub format: String,
    pub format_version: u32,
    pub sections: Vec<Section>,
    pub instructions: Vec<Instruction>,
}
