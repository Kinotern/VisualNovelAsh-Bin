//! 引擎插件的公共件。宿主（核心、命令行、界面）不依赖它：改它不影响主程序。

pub mod bytes;
pub mod cli;
pub mod exe;
pub mod frame;
pub mod gallery;
pub mod groups;
pub mod incremental;
pub mod l2d;
pub mod pairs;
pub mod palette;
pub mod pic;
pub mod preview;
pub mod psd;
pub mod spm;
pub mod spm_view;
pub mod tomlfmt;
