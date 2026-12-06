//! LINK 条目与 params 数据块使用的压缩：LZSS（flag 1）与 BMR（flag 2）。
//!
//! 解码器都很严格：截断、越界引用、大小不符一律报错，不产出半截结果。

mod bits;
pub use bits::{BitReader, BitWriter};
pub mod bmr;
pub mod huffman;
pub mod lzss;

/// 单个解码缓冲的上限。声明的大小来自不可信的文件头，解码器不会超出它分配内存。
pub const MAX_OUTPUT: usize = 512 * 1024 * 1024;
