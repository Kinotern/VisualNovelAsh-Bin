//! 共享 PSB/E-mote 读取模块。与 KiriKiri 插件使用同一份源码，不链接插件 DLL 入口。

#[macro_use]
extern crate vnab_core;

#[path = "../../../engines/krkr/src/io.rs"]
pub mod io;
// 同一份 PSB 源码里的流式索引辅助函数由 KiriKiri 插件调用；本库只用完整 PSB 解析。
#[allow(dead_code)]
#[path = "../../../engines/krkr/src/psb.rs"]
pub mod psb;

// 本库的单元测试只覆盖 PSB 结构；E-mote 的完整样本测试仍在 KiriKiri 插件。
#[cfg(not(test))]
#[path = "../../../engines/krkr/src/emote/mod.rs"]
pub mod emote;

pub mod images {
    /// RGBA8 图片；与 KiriKiri 的 E-mote 渲染输出相同。
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct Image {
        pub width: u32,
        pub height: u32,
        pub rgba: Vec<u8>,
    }
}
