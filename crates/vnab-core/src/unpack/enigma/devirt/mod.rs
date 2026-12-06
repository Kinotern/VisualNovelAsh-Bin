//! Enigma Protector x86 / x64 静态加载器分析与 VM 反虚拟化（源自 enigma-rs，Apache-2.0）。

mod analysis;
pub mod budget;
pub(crate) mod partition;
pub mod x64;
pub mod x86;

pub use analysis::{Analysis, Architecture, NativeCode};
