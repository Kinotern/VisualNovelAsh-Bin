//! 改编自 vnlens (https://github.com/bfloat16/vnlens)，MIT 协议，详见 THIRD_PARTY_NOTICES.md。
//! 共享脚本 IR：强类型语义词表、无损数据模型与文本渲染。
mod model;
mod render;
pub use model::{Arg, Attribute, Instruction, Opcode, Script, Section, Span, Token, VERSION, Value};

mod argument;
mod qualifier;
pub use argument::{ArgName, NativeArg};
pub use qualifier::Qualifier;
mod operation;
pub use operation::{
    AudioOperation, BasicOperation, Category, ControlFlowOperation, DataOperation, EffectOperation, ImageOperation, Operation, RuntimeOperation,
    StorageOperation, TextOperation, VideoOperation,
};
