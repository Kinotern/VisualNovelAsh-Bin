//! x64 静态抽象解释、VM 控制流恢复与原生代码生成（源自 enigma-rs，Apache-2.0）。

mod analysis;
use super::{budget, partition};
mod codegen;
pub mod cpu;
mod demand;
mod graph;
mod ir;
mod lift;
mod native;
mod optimize;
mod profile;
pub mod runtime;
mod switch;

pub use analysis::Analysis;
