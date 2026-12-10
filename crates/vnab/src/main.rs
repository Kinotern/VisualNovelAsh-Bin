//! 无控制台窗口的 GUI 启动器；命令行入口位于 `vnab-cli.exe`。

#![cfg_attr(windows, windows_subsystem = "windows")]

#[macro_use]
extern crate vnab_core;

use std::path::PathBuf;

/// `lib/vnab_gui.dll` 入口 ABI 版本（须与 `crates/vnab-gui` 保持一致）。
const GUI_ABI: u32 = 1;

#[cfg(windows)]
fn show_error(message: &str) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{MB_ICONERROR, MB_OK, MessageBoxW};

    let title: Vec<u16> = "vnab".encode_utf16().chain(Some(0)).collect();
    let message: Vec<u16> = message.encode_utf16().chain(Some(0)).collect();
    // SAFETY: both strings are NUL-terminated and remain valid for this synchronous call.
    unsafe { MessageBoxW(std::ptr::null_mut(), message.as_ptr(), title.as_ptr(), MB_OK | MB_ICONERROR) };
}

#[cfg(not(windows))]
fn show_error(message: &str) {
    eprintln!("{message}");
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
                            let code = unsafe { func(GUI_ABI, ptrs.len(), ptrs.as_ptr(), lens.as_ptr(), u8::from(double_clicked)) };
                            if code != 0 {
                                show_error(&trf!(
                                    "桌面界面启动失败（退出码 {code}），请查看 logs 目录",
                                    "Desktop UI failed (exit code {code}); check the logs folder"
                                ));
                            }
                            return code;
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
    show_error(&trf!("无法加载桌面界面库 lib/vnab_gui.dll：{err}", "Cannot load desktop UI library lib/vnab_gui.dll: {err}"));
    1
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("gui") => std::process::exit(launch_gui(args.get(1..).unwrap_or_default(), false)),
        None => std::process::exit(launch_gui(&[], true)),
        _ => std::process::exit(launch_gui(&args, false)),
    }
}
