//! `lib/vnab_gui.dll`：GPUI 资源浏览器与立绘查看器动态库，由轻量化入口 `vnab.exe` 按需加载。

#[macro_use]
extern crate vnab_core;

#[cfg(all(windows, feature = "agent-debug"))]
pub mod agent_debug;
mod app;
mod cache;
mod console;
mod console_log;
mod input;
mod menu;
mod model;
mod nav;
mod preview;
pub mod props;
pub mod scrollbar;
mod search;
mod settings;
mod settings_view;
mod theme;
mod touch;
mod vfs;
mod viewer;

use std::path::PathBuf;

use gpui::{App, AppContext, Application, Bounds, TitlebarOptions, WindowBounds, WindowOptions, px, size};
use vnab_core::task::Level;

/// `lib/vnab_gui.dll` 入口 ABI 版本（须与 `crates/vnab` 启动器保持一致）。
pub const GUI_ABI: u32 = 1;

#[cfg(windows)]
mod winconsole {
    use windows_sys::Win32::System::Console::AllocConsole;

    pub fn attach_new() {
        // SAFETY: allocates a console for this process; no preconditions.
        unsafe { AllocConsole() };
    }
}

#[cfg(not(windows))]
mod winconsole {
    pub fn attach_new() {}
}

/// `vnab gui` 命令行参数。
#[derive(Debug, Default, PartialEq, Eq)]
struct GuiArgs {
    /// `--viewer <game>`：直接打开指定游戏的立绘查看器。
    viewer: Option<PathBuf>,
    /// `-w <work>` / `--work <work>`：自定义工作目录（由 CLI `pic viewer` 透传）。
    work: Option<PathBuf>,
    /// 初始打开的目录列表。
    roots: Vec<PathBuf>,
    /// 命令行参数错误（不会静默忽略，启动后输出至控制台）。
    errors: Vec<String>,
}

fn parse_gui_args(args: &[String]) -> GuiArgs {
    let mut g = GuiArgs::default();
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--viewer" | "-v" => match it.next().filter(|v| !v.is_empty() && !v.starts_with('-')) {
                Some(dir) => g.viewer = Some(PathBuf::from(dir)),
                None => g.errors.push(trf!("参数 {a} 缺少游戏目录", "Argument {a} requires a game directory")),
            },
            "--work" | "-w" => match it.next().filter(|v| !v.is_empty() && !v.starts_with('-')) {
                Some(dir) => g.work = Some(PathBuf::from(dir)),
                None => g.errors.push(trf!("参数 {a} 缺少工作目录", "Argument {a} requires a work directory")),
            },
            s if s.starts_with("--work=") || s.starts_with("-w=") => match s.split_once('=').map(|(_, d)| d).filter(|d| !d.is_empty()) {
                Some(dir) => g.work = Some(PathBuf::from(dir)),
                None => g.errors.push(trf!("参数 {s} 的目录不能为空", "Directory in {s} cannot be empty")),
            },
            s if s.starts_with('-') => {
                g.errors.push(trf!("未知的界面启动参数：{s}", "Unknown GUI argument: {s}"));
            }
            _ => g.roots.push(PathBuf::from(a)),
        }
    }
    g
}

/// 主窗口初始配置：恢复上次尺寸（或最大化），不超过屏幕的 92%，不小于 760×480。
fn window_options(cx: &App) -> WindowOptions {
    // 坏了的设置文件由 run_gui 报（它先读）；这里读不到就按默认大小。
    let saved = settings::Settings::load().ok().and_then(|s| s.window);
    let screen = cx.primary_display().map(|d| d.bounds().size);
    let (mut w, mut h) = saved.map_or((1500., 900.), |s| (s.width, s.height));
    if let Some(s) = screen {
        w = w.min(f32::from(s.width) * 0.92);
        h = h.min(f32::from(s.height) * 0.92);
    }
    let bounds = Bounds::centered(None, size(px(w.max(760.)), px(h.max(480.))), cx);
    WindowOptions {
        window_bounds: Some(if saved.is_some_and(|s| s.maximized) { WindowBounds::Maximized(bounds) } else { WindowBounds::Windowed(bounds) }),
        window_min_size: Some(size(px(760.), px(480.))),
        titlebar: Some(TitlebarOptions { title: Some("vnab".into()), ..Default::default() }),
        ..Default::default()
    }
}

/// 打开主浏览窗口，并将 `extra_notes` 记录到控制台。
fn open_browser(roots: Vec<PathBuf>, extra_notes: Vec<(Level, String, String)>, cx: &mut App) {
    match cx.open_window(window_options(cx), |window, cx| cx.new(|cx| app::Browser::new(roots, window, cx))) {
        Ok(handle) => {
            let mut notes = extra_notes;
            notes.extend(plugin_notes());
            let _ = handle.update(cx, |b, window, cx| {
                window.set_window_title("vnab");
                for (level, title, text) in notes {
                    b.put(vnab_core::log::Line { level, cat: title, text, ..Default::default() });
                }
                cx.notify();
            });
        }
        Err(e) => {
            winconsole::attach_new();
            eprintln!("{}", trf!("无法打开窗口：{e:#}", "Cannot open the window: {e:#}"));
            let _ = std::io::stdin().read_line(&mut String::new());
            cx.quit();
        }
    }
}

/// 汇总插件加载异常信息，供控制台输出。
fn plugin_notes() -> Vec<(Level, String, String)> {
    let title = || vnab_core::log::Cat::Plugin.name().to_owned();
    let mut out: Vec<_> = vnab_core::plugin::problems()
        .into_iter()
        .map(|p| (Level::Error, title(), trf!("{} 未加载 — {}", "{} not loaded — {}", p.path.display(), p.error)))
        .collect();
    if vnab_core::engine::engines().is_empty() {
        let text = trf!(
            "没有引擎插件：把 vnab_*.dll 放到 {}",
            "no engine plugins: put vnab_*.dll into {}",
            vnab_core::plugin::folder().map_or_else(|e| format!("{e:#}"), |p| p.display().to_string())
        );
        out.push((Level::Error, title(), text));
    }
    out
}

/// 识别并打开 `dir` 对应的游戏（在 `vnab gui --viewer` 的后台线程中执行）。
fn open_game_at(dir: &std::path::Path) -> anyhow::Result<(std::sync::Arc<dyn vnab_core::engine::Game>, vnab_core::browse::EngineSettings, String)> {
    let Some(id) = vnab_core::engine::identify(dir, &vnab_core::Task::silent())? else {
        anyhow::bail!("{}", trf!("{} 不是已知的游戏目录", "{} is not a recognised game directory", dir.display()));
    };
    let game = id.engine.open(&id.root)?;
    let settings = settings::Settings::load()?.engine(id.engine.id());
    let name = id.root.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    Ok((game, settings, name))
}

fn run_gui(mut args: GuiArgs) {
    match vnab_core::run_log::init() {
        Ok(path) => vnab_core::run_log::message(format!("GUI 启动 · {}", path.display())),
        Err(e) => args.errors.push(trf!("无法在程序目录创建运行日志：{e}", "Cannot create a run log beside the executable: {e}")),
    }
    let work = args.work;
    let arg_errors = args.errors;
    Application::new().with_assets(theme::Assets).run(move |cx: &mut App| {
        input::bind_keys(cx);
        app::bind_keys(cx);
        // 若设置文件损坏，首次读取会将其重命名备份并返回错误（后续读取回退默认值），错误日志写入主窗口控制台。
        let (saved, problem) = match settings::Settings::load() {
            Ok(s) => (s, None),
            Err(e) => (settings::Settings::default(), Some((Level::Error, tr!("设置", "Settings").to_owned(), format!("{e:#}")))),
        };
        let mut init_notes: Vec<(Level, String, String)> = problem.into_iter().collect();
        for err in &arg_errors {
            init_notes.push((Level::Error, tr!("启动参数", "Startup arguments").to_owned(), err.clone()));
        }
        theme::set_dark(saved.dark);
        saved.apply_cache_limit();
        touch::set_mouse_pan(saved.mouse_pan);
        touch::install(cx);
        cx.on_window_closed(|cx| {
            if cx.windows().is_empty() {
                cx.quit();
            }
        })
        .detach();
        match args.viewer {
            Some(dir) => {
                if !init_notes.is_empty() {
                    open_browser(Vec::new(), init_notes, cx);
                }
                // 在后台线程识别游戏，随后由立绘查看器展示加载进度并构建图库；若该目录不是游戏，则退回主窗口打开该目录并报错。
                let (tx, rx) = std::sync::mpsc::channel();
                let d = dir.clone();
                std::thread::spawn(move || {
                    let _ = tx.send(open_game_at(&d).map_err(|e| format!("{e:#}")));
                });
                cx.spawn(async move |cx| {
                    let result = loop {
                        if let Ok(r) = rx.try_recv() {
                            break r;
                        }
                        cx.background_executor().timer(std::time::Duration::from_millis(50)).await;
                    };
                    let _ = cx.update(|cx| match result {
                        Ok((game, settings, title)) => viewer::open_game(game, settings, title, work.clone(), cx),
                        Err(e) => open_browser(vec![dir], vec![(Level::Error, tr!("立绘查看器", "Character viewer").to_owned(), e)], cx),
                    });
                })
                .detach();
            }
            None => open_browser(args.roots, init_notes, cx),
        }
        cx.activate(true);
    });
}

/// 若可执行文件本身位于游戏目录内，则以该目录作为起始位置；识别出错时返回错误信息而非静默吞错。
fn exe_game() -> (Vec<PathBuf>, Vec<String>) {
    let dir = match std::env::current_exe() {
        Ok(p) => match p.parent() {
            Some(d) => d.to_path_buf(),
            None => return (Vec::new(), Vec::new()),
        },
        Err(err) => return (Vec::new(), vec![trf!("无法获取当前程序路径：{err}", "Cannot determine current executable path: {err}")]),
    };
    match vnab_core::engine::identify(&dir, &vnab_core::Task::silent()) {
        Ok(Some(id)) => (vec![id.root], Vec::new()),
        Ok(None) => (Vec::new(), Vec::new()),
        Err(err) => (Vec::new(), vec![trf!("识别程序所在目录失败（{}）：{err:#}", "Failed to identify executable directory ({}): {err:#}", dir.display())]),
    }
}

/// 由 `vnab.exe` 在双击或 `vnab gui` 时动态调用的唯一 C 入口。
///
/// # Safety
/// 当 `argc > 0` 时，`argv` 与 `lens` 必须各自指向长度至少为 `argc` 的有效数组，且每项 `(argv[i], lens[i])` 指向可读字节切片。
#[unsafe(no_mangle)]
pub unsafe extern "C" fn vnab_gui_run(abi: u32, argc: usize, argv: *const *const u8, lens: *const usize, double_clicked: u8) -> i32 {
    vnab_core::i18n::init();
    if abi != GUI_ABI {
        eprintln!("{}", trf!("vnab_gui.dll 接口版本不匹配：收到 {abi}，需要 {GUI_ABI}", "vnab_gui.dll ABI mismatch: got {abi}, expected {GUI_ABI}"));
        return 2;
    }
    let mut args = Vec::with_capacity(argc);
    if argc > 0 {
        if argv.is_null() || lens.is_null() {
            return 2;
        }
        for i in 0..argc {
            // SAFETY: caller guarantees `argv` and `lens` each contain at least `argc` readable elements.
            let ptr = unsafe { *argv.add(i) };
            let len = unsafe { *lens.add(i) };
            if len == 0 {
                args.push(String::new());
            } else if ptr.is_null() {
                eprintln!("{}", trf!("vnab_gui.dll 启动参数第 {i} 项指针为空（长度 {len}）", "vnab_gui.dll argument #{i} has null pointer with len {len}"));
                return 2;
            } else {
                // SAFETY: caller guarantees `ptr` points to `len` readable bytes.
                let slice = unsafe { std::slice::from_raw_parts(ptr, len) };
                match std::str::from_utf8(slice) {
                    Ok(s) => args.push(s.to_owned()),
                    Err(err) => {
                        eprintln!("{}", trf!("vnab_gui.dll 启动参数第 {i} 项不是有效的 UTF-8：{err}", "vnab_gui.dll argument #{i} is not valid UTF-8: {err}"));
                        return 2;
                    }
                }
            }
        }
    }
    let ok = std::panic::catch_unwind(move || {
        vnab_core::i18n::init();
        vnab_media::link();
        vnab_core::plugin::load();
        if double_clicked != 0 {
            let (roots, errors) = exe_game();
            run_gui(GuiArgs { roots, errors, ..GuiArgs::default() });
        } else {
            run_gui(parse_gui_args(&args));
        }
    })
    .is_ok();
    if !ok {
        vnab_core::run_log::message("GUI 运行时发生未捕获的 panic");
    }
    vnab_core::run_log::finish();
    if ok { 0 } else { 1 }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(a: &[&str]) -> Vec<String> {
        a.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn gui_command_line() {
        assert_eq!(parse_gui_args(&[]), GuiArgs::default());
        assert_eq!(parse_gui_args(&args(&[r"D:\a", r"E:\b"])).roots, vec![PathBuf::from(r"D:\a"), PathBuf::from(r"E:\b")]);
        let g = parse_gui_args(&args(&["--viewer", r"D:\My Game", "-w", r"E:\work"]));
        assert_eq!(g.viewer, Some(PathBuf::from(r"D:\My Game")));
        assert_eq!(g.work, Some(PathBuf::from(r"E:\work")));
        assert!(g.roots.is_empty() && g.errors.is_empty());
        assert_eq!(parse_gui_args(&args(&["--work=E:\\w"])).work, Some(PathBuf::from(r"E:\w")));
        let missing_viewer = parse_gui_args(&args(&["--viewer"]));
        assert_eq!(missing_viewer.viewer, None);
        assert_eq!(missing_viewer.errors.len(), 1);
        let bad = parse_gui_args(&args(&["--work=", "--unknown-flag", "-w"]));
        assert_eq!(bad.errors.len(), 3);
        assert!(bad.roots.is_empty());
    }
}
