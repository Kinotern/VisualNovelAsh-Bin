//! vnab 的 GX4 / NeXAS 引擎插件：
//! `PAC VER-1.00` 封包（两种条目域变体）、`Stand_c.pac` 的 QuickLZ 容器、
//! UnityFS 资产束（内嵌类型树 → Texture2D / AudioClip / VideoClip）、`SPM VER-2.0x` 图集元数据。
//!
//! 格式细节见 `开发文档/2026_12_07_0842_pac查看支持规划.md` 与样本目录里的逆向记录。

#[macro_use]
extern crate vnab_core;

pub mod cmd;
pub mod assets;
pub mod common_strings;
pub mod engine;
pub mod gallery;
pub mod fsb;
mod setup_packets;
pub mod game;
pub mod lz4;
pub mod pac;
pub mod qlz;
pub mod spm;
pub mod spm_view;
pub mod unity;

#[cfg(test)]
mod smoke3;

use std::path::Path;

/// 读文件头 16 字节；不足 16 字节返回 `None`。
#[must_use]
pub fn head16(path: &Path) -> Option<[u8; 16]> {
    use std::io::Read as _;
    let mut f = std::fs::File::open(path).ok()?;
    let mut buf = [0u8; 16];
    let n = f.read(&mut buf).ok()?;
    (n == 16).then_some(buf)
}

/// 人类可读尺寸（与 nab_core::log::size 同义，避免模块间再导一次）。
#[must_use]
pub fn unity_fmt_size(bytes: u64) -> String {
    vnab_core::log::size(bytes)
}

/// 只读读整个文件（错误带路径上下文）。
pub fn fsread(path: &Path) -> anyhow::Result<Vec<u8>> {
    use anyhow::Context as _;
    std::fs::read(path).with_context(|| path.display().to_string())
}

#[cfg(test)]
mod plugin_tests {
    #[test]
    fn engine_is_registered() {
        assert!(vnab_core::engine::by_id("gx4").is_some());
    }
}

