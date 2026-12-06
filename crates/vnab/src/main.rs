//! `vnab` 轻量级入口程序：
//!
//! - 双击启动或 `vnab gui [参数…]`：按需加载 `<exe目录>/lib/vnab_gui.dll` 打开 GPUI 桌面浏览器 / 立绘查看器；
//! - 其余全部命令行 / 交互菜单任务：直接运行 [`vnab_cli`]，不加载 GPUI 与图形栈，轻量秒开。

#[macro_use]
extern crate vnab_core;

use std::path::PathBuf;

/// `lib/vnab_gui.dll` 入口 ABI 版本（须与 `crates/vnab-gui` 保持一致）。
const GUI_ABI: u32 = 1;

#[cfg(windows)]
mod winconsole {
    use windows_sys::Win32::System::Console::{AllocConsole, FreeConsole, GetConsoleProcessList};

    /// 由资源管理器双击启动时控制台仅包含当前进程；从终端启动时还包含父 Shell 进程。
    pub fn double_clicked() -> bool {
        let mut ids = [0u32; 4];
        // SAFETY: the buffer length matches the count passed.
        unsafe { GetConsoleProcessList(ids.as_mut_ptr(), 4) == 1 }
    }

    pub fn release() {
        // SAFETY: detaches this process from its console; no preconditions.
        unsafe { FreeConsole() };
    }

    pub fn attach_new() {
        // SAFETY: allocates a console for this process; no preconditions.
        unsafe { AllocConsole() };
    }
}

#[cfg(not(windows))]
mod winconsole {
    pub fn double_clicked() -> bool {
        false
    }
    pub fn release() {}
    pub fn attach_new() {}
}

fn gui_dll_path() -> Result<PathBuf, String> {
    let file = format!("{}vnab_gui{}", std::env::consts::DLL_PREFIX, std::env::consts::DLL_SUFFIX);
    let exe = std::env::current_exe().map_err(|e| trf!("无法定位程序自身路径：{e}", "Cannot locate running executable: {e}"))?;
    let dir = exe.parent().ok_or_else(|| trf!("{} 没有上一级目录", "{} has no parent folder", exe.display()))?;
    Ok(dir.join("lib").join(file))
}

fn launch_gui(args: &[String], double_clicked: bool) -> i32 {
    type GuiRunFn = unsafe extern "C" fn(abi: u32, argc: usize, argv: *const *const u8, lens: *const usize, double_clicked: u8) -> i32;

    let err = match gui_dll_path() {
        Ok(path) if !path.is_file() => trf!("未找到 {}", "{} not found", path.display()),
        Ok(path) => {
            // SAFETY: loads the workspace-built `lib/vnab_gui.dll` to invoke its single C entry point `vnab_gui_run`.
            match unsafe { libloading::Library::new(&path) } {
                Ok(lib) => {
                    // SAFETY: symbol signature matches `vnab_gui_run` exported by `crates/vnab-gui`.
                    match unsafe { lib.get::<GuiRunFn>(b"vnab_gui_run\0") } {
                        Ok(sym) => {
                            let func = *sym;
                            // 保持 GUI 运行库常驻到进程退出，避免 Windows 下 GPUI / Direct3D 线程局部析构在 DLL 卸载时崩溃。
                            std::mem::forget(lib);
                            let ptrs: Vec<*const u8> = args.iter().map(|s| s.as_ptr()).collect();
                            let lens: Vec<usize> = args.iter().map(String::len).collect();
                            // SAFETY: `ptrs` and `lens` have the same length as `args` and remain valid for the entire FFI call.
                            return unsafe { func(GUI_ABI, ptrs.len(), ptrs.as_ptr(), lens.as_ptr(), u8::from(double_clicked)) };
                        }
                        Err(e) => format!("{}: {e}", path.display()),
                    }
                }
                Err(e) => format!("{}: {e}", path.display()),
            }
        }
        Err(e) => e,
    };

    vnab_core::i18n::init();
    if double_clicked {
        winconsole::attach_new();
    }
    eprintln!("{}", trf!("无法加载桌面界面库 lib/vnab_gui.dll：{err}", "Cannot load desktop UI library lib/vnab_gui.dll: {err}"));
    if double_clicked {
        let _ = std::io::stdin().read_line(&mut String::new());
    }
    1
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("gui") => std::process::exit(launch_gui(args.get(1..).unwrap_or_default(), false)),
        None if winconsole::double_clicked() => {
            winconsole::release();
            std::process::exit(launch_gui(&[], true));
        }
        _ => {
            vnab_core::i18n::init();
            vnab_media::link();
            vnab_core::plugin::load();
            std::process::exit(vnab_cli::main(&args));
        }
    }
}
