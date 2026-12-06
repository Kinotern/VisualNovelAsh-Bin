//! x86 静态抽象解释、Loader Token 分析与 Switch VM 原生代码生成（源自 enigma-rs，Apache-2.0）。

pub(crate) use super::{budget, partition};
mod analysis;
pub mod codegen;
pub mod cpu;
pub mod demand;
pub mod graph;
pub mod ir;
pub mod lift;
pub mod loader;
pub mod memory;
pub mod native;
pub mod native_layout;
pub mod optimize;
pub mod switch;
pub mod vm;

pub use analysis::Analysis;
