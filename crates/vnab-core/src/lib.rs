//! vnab 核心库：共享任务模型（进度 / 取消 / 错误汇总）、界面语言、写保护、
//! 字素感知截断、脚本 IR 与引擎无关浏览模型；无 GUI 依赖。

/// 按当前界面语言选择文本：`tr!(中文, English)`。
#[macro_export]
macro_rules! tr {
    ($zh:expr, $en:expr $(,)?) => {
        if $crate::i18n::zh() { $zh } else { $en }
    };
}

/// 格式化版 `tr!`：`trf!("共 {n} 个", "{n} items")`。
#[macro_export]
macro_rules! trf {
    ($zh:literal, $en:literal $(, $a:expr)* $(,)?) => {
        if $crate::i18n::zh() { format!($zh $(, $a)*) } else { format!($en $(, $a)*) }
    };
}

pub mod browse;
pub mod cache;
pub mod control;
pub mod diff;
pub mod encoding;
pub mod engine;
pub mod fsx;
pub mod i18n;
pub mod inspect;
pub mod ir;
pub mod log;
pub mod media;
pub mod pe;
pub mod pe_audit;
pub mod pe_icon;
pub mod plugin;
pub mod port;
pub mod run_log;
pub mod search;
pub mod scene;
pub mod task;
pub mod text;
pub mod tree;
pub mod unpack;
pub mod workplace;

pub use task::{Cancelled, Task};
// 重导出供 `register_engine!` 宏使用。
pub use inventory;
