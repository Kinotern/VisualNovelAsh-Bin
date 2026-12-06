//! 基于 DLL 的引擎插件体系。
//!
//! 每个引擎 crate 编译为 `cdylib`，由 [`register_engine!`](crate::register_engine) 导出单个 C 入口函数。
//! 宿主启动时加载 `plugin\vnab_*.dll`（[`load`]）并包装为普通 [`Engine`](crate::engine::Engine)；
//! 所有跨边界调用均编码为消息（[`abi`]、[`wire`]）。宿主与插件互不依赖对方的编译器、分配器或库版本，
//! 仅依赖接口版本号（[`abi::ABI`]）。

pub mod abi;
pub mod guest;
mod host;
#[doc(hidden)]
pub mod verify;
pub mod wire;

pub use host::{Plugin, Problem, folder, load, on_failure, plugins, problems};
pub(crate) use host::{engines, loopback};

/// 嵌入每个 vnab 二进制的自标识特征串：识别流程据此跳过 vnab 自身
/// （程序可能放在游戏目录内，且其引擎代码本身包含待匹配的引擎特征串）。
static SELF: [u8; 34] = *b"vnab image 6b1f94c2-own-executable";

/// 返回自标识特征串并确保其保留在编译产物中。
pub(crate) fn mark() -> &'static [u8] {
    std::hint::black_box(&SELF)
}

/// 返回当前代码所属模块文件路径（插件 DLL 或宿主可执行文件）。
#[must_use]
pub fn module_path() -> Option<std::path::PathBuf> {
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStringExt as _;
        use windows_sys::Win32::System::LibraryLoader::{
            GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT, GetModuleFileNameW, GetModuleHandleExW,
        };
        let mut module = std::ptr::null_mut();
        let flags = GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT;
        // SAFETY: the address is inside this module; the handle is only used below.
        let found = unsafe { GetModuleHandleExW(flags, SELF.as_ptr().cast(), &raw mut module) };
        let mut buf = vec![0u16; 1 << 15];
        // SAFETY: the buffer's length is passed as it is.
        let n = if found == 0 { 0 } else { unsafe { GetModuleFileNameW(module, buf.as_mut_ptr(), buf.len() as u32) } };
        let path = buf.get(..n as usize).filter(|b| !b.is_empty()).map(std::ffi::OsString::from_wide);
        path.map(std::path::PathBuf::from)
    }
    #[cfg(not(windows))]
    {
        std::env::current_exe().ok()
    }
}
