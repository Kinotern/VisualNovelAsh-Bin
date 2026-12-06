//! 界面语言设置：`false` = 英文，`true` = 中文；默认跟随系统界面语言。
//!
//! 浏览器配置保存在 `%APPDATA%\vnab\browser.toml` 的 `lang` 字段；环境变量 `VNAB_LANG=zh|en` 优先级更高。

use std::cell::Cell;
use std::sync::atomic::{AtomicBool, Ordering};

static ZH: AtomicBool = AtomicBool::new(false);

thread_local! {
    /// 线程局部语言覆盖：供双语契约测试与 FFI 分发使用，避免多线程竞争全局 `ZH`。
    static THREAD_ZH: Cell<Option<bool>> = const { Cell::new(None) };
}

#[must_use]
pub fn zh() -> bool {
    THREAD_ZH.with(Cell::get).unwrap_or_else(|| ZH.load(Ordering::Relaxed))
}

pub fn set_zh(on: bool) {
    ZH.store(on, Ordering::Relaxed);
}

/// 在当前线程内临时将界面语言设为 `on` 并执行 `f`（正常返回或 panic 展开时均自动恢复）。
pub fn with_zh<R>(on: bool, f: impl FnOnce() -> R) -> R {
    struct Guard(Option<bool>);
    impl Drop for Guard {
        fn drop(&mut self) {
            THREAD_ZH.with(|c| c.set(self.0));
        }
    }
    let prev = THREAD_ZH.with(|c| c.replace(Some(on)));
    let _guard = Guard(prev);
    f()
}

/// 覆盖界面语言的环境变量名（取值 `zh` 或 `en`）。
pub const LANG_ENV: &str = "VNAB_LANG";

/// 当前界面语言代码（`"zh"` 或 `"en"`）。
#[must_use]
pub fn lang_code() -> &'static str {
    if zh() { "zh" } else { "en" }
}

/// 系统界面语言是否为中文。
#[must_use]
pub fn system_zh() -> bool {
    #[cfg(windows)]
    {
        // LANGID 低 10 位为主语言 ID，0x04 表示中文。
        // SAFETY: no arguments, no preconditions.
        (unsafe { windows_sys::Win32::Globalization::GetUserDefaultUILanguage() } & 0x3FF) == 0x04
    }
    #[cfg(not(windows))]
    {
        std::env::var("LANG").is_ok_and(|l| l.starts_with("zh"))
    }
}

/// 未显式指定时的默认语言代码：跟随系统界面语言。
#[must_use]
pub fn system_lang() -> &'static str {
    if system_zh() { "zh" } else { "en" }
}

/// 按“环境变量 → 浏览器配置文件 → 系统语言”顺序初始化界面语言。
pub fn init() {
    let from_env = std::env::var(LANG_ENV).ok();
    let lang = from_env.or_else(|| {
        // 此处仅读取界面语言；配置文件的读取错误留待配置模块统一上报。
        let text = std::fs::read_to_string(crate::fsx::settings_file("browser.toml").ok()?).ok()?;
        let table: toml::Table = toml::from_str(&text).ok()?;
        table.get("lang")?.as_str().map(str::to_owned)
    });
    set_zh(lang.map_or_else(system_zh, |l| l.eq_ignore_ascii_case("zh")));
}
