//! 按名字认的导入函数：打开 / 读取文件的（名字流到这里就算文件名），和拼字符串的（照它们的语义算名字）。
//!
//! 参数位置都是 Win32 / C 运行库的公开原型（stdcall / cdecl，第 n 个栈参数）。

/// 读取函数还要看的另一个参数：值是常数时决定这次调用算不算“读”。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Filter {
    None,
    /// `CreateFile` 的 `dwCreationDisposition`：`CREATE_NEW`(1)、`CREATE_ALWAYS`(2) 是新建文件写，不算。
    NotCreate(u8),
    /// `fopen` 一类的模式串：以 `w`、`a` 开头的是写，不算。
    ReadMode(u8),
    /// 标志参数里要有这一位才是按文件名（`LoadImage` 的 `LR_LOADFROMFILE`、`PlaySound` 的 `SND_FILENAME`）。
    Flag(u8, u32),
}

/// 一个导入函数的语义。参数号从 0 数（栈参数）；`w` 是字符宽度（A 版 1，W 版 2）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Imp {
    /// 第 `arg` 个参数是要打开 / 读的文件名。
    Sink { arg: u8, w: u8, filter: Filter },
    /// `dst` ← `src` 的内容。
    Copy { dst: u8, src: u8, w: u8 },
    /// `dst` 后面接上 `src`。
    Cat { dst: u8, src: u8, w: u8 },
    /// `dst` ← 按 `fmt` 格式化，可变参数从 `first` 起。
    Format { dst: u8, fmt: u8, first: u8, w: u8 },
    /// `dst` ← `a` + `\` + `b`（`PathCombine`）。
    Combine { dst: u8, a: u8, b: u8, w: u8 },
    /// `dst` 后面接 `\` 和 `b`（`PathAppend`）。
    Append { dst: u8, b: u8, w: u8 },
    /// `buf` ← 程序自己的路径（`GetModuleFileName`）。
    Module { buf: u8 },
    /// `buf` ← 当前目录。
    CurDir { buf: u8 },
}

/// 导入函数名 → 语义；不认识的是 None。
#[must_use]
pub fn of(func: &str) -> Option<Imp> {
    use Filter as F;
    let (base, w) = match func.strip_suffix('W') {
        Some(b) if func.len() > 1 && is_aw(b) => (b, 2),
        _ => match func.strip_suffix('A') {
            Some(b) if is_aw(b) => (b, 1),
            _ => (func, 0),
        },
    };
    let sink = |arg, w, filter| Some(Imp::Sink { arg, w, filter });
    match (base, w) {
        ("CreateFile", 1 | 2) => sink(0, w, F::NotCreate(4)),
        ("OpenFile", 0) | ("_lopen", 0) => sink(0, 1, F::None),
        ("GetPrivateProfileString", 1 | 2) => sink(5, w, F::None),
        ("GetPrivateProfileInt", 1 | 2) | ("GetPrivateProfileSection", 1 | 2) => sink(3, w, F::None),
        ("GetPrivateProfileStruct", 1 | 2) => sink(4, w, F::None),
        ("GetPrivateProfileSectionNames", 1 | 2) => sink(2, w, F::None),
        ("mmioOpen", 1 | 2) => sink(0, w, F::None),
        ("LoadImage", 1 | 2) => sink(1, w, F::Flag(5, 0x10)),
        ("LoadCursorFromFile", 1 | 2) | ("AddFontResource", 1 | 2) | ("AddFontResourceEx", 1 | 2) => sink(0, w, F::None),
        ("PlaySound", 1 | 2) => sink(0, w, F::Flag(2, 0x0002_0000)),
        ("D3DXCreateTextureFromFile", 1 | 2) | ("D3DXCreateTextureFromFileEx", 1 | 2) => sink(1, w, F::None),
        ("lstrcpy", 1 | 2) | ("lstrcpyn", 1 | 2) => Some(Imp::Copy { dst: 0, src: 1, w }),
        ("lstrcat", 1 | 2) => Some(Imp::Cat { dst: 0, src: 1, w }),
        ("wsprintf", 1 | 2) => Some(Imp::Format { dst: 0, fmt: 1, first: 2, w }),
        ("PathCombine", 1 | 2) => Some(Imp::Combine { dst: 0, a: 1, b: 2, w }),
        ("PathAppend", 1 | 2) => Some(Imp::Append { dst: 0, b: 1, w }),
        ("GetModuleFileName", 1 | 2) => Some(Imp::Module { buf: 1 }),
        ("GetCurrentDirectory", 1 | 2) => Some(Imp::CurDir { buf: 1 }),
        _ => crt(func),
    }
}

/// `xxxA` / `xxxW` 的 `xxx` 是 Win32 名字（首字母大写、或 `lstr`、`mmio`、`wsprintf` 这种）。
fn is_aw(base: &str) -> bool {
    base.chars().next().is_some_and(|c| c.is_ascii_uppercase()) || ["lstrcpy", "lstrcpyn", "lstrcat", "mmioOpen", "wsprintf"].contains(&base)
}

/// C 运行库（cdecl）。
fn crt(func: &str) -> Option<Imp> {
    use Filter as F;
    let f = func.trim_start_matches('_');
    Some(match f {
        "fopen" | "fsopen" => Imp::Sink { arg: 0, w: 1, filter: F::ReadMode(1) },
        "wfopen" | "wfsopen" => Imp::Sink { arg: 0, w: 2, filter: F::ReadMode(1) },
        "fopen_s" => Imp::Sink { arg: 1, w: 1, filter: F::ReadMode(2) },
        "wfopen_s" => Imp::Sink { arg: 1, w: 2, filter: F::ReadMode(2) },
        "open" | "sopen" => Imp::Sink { arg: 0, w: 1, filter: F::None },
        "sopen_s" => Imp::Sink { arg: 1, w: 1, filter: F::None },
        "wopen" | "wsopen" => Imp::Sink { arg: 0, w: 2, filter: F::None },
        "wsopen_s" => Imp::Sink { arg: 1, w: 2, filter: F::None },
        "strcpy" | "mbscpy" | "strncpy" => Imp::Copy { dst: 0, src: 1, w: 1 },
        "wcscpy" | "wcsncpy" => Imp::Copy { dst: 0, src: 1, w: 2 },
        "strcpy_s" | "mbscpy_s" | "strncpy_s" => Imp::Copy { dst: 0, src: 2, w: 1 },
        "wcscpy_s" | "wcsncpy_s" => Imp::Copy { dst: 0, src: 2, w: 2 },
        "strcat" | "mbscat" | "strncat" => Imp::Cat { dst: 0, src: 1, w: 1 },
        "wcscat" | "wcsncat" => Imp::Cat { dst: 0, src: 1, w: 2 },
        "strcat_s" | "mbscat_s" | "strncat_s" => Imp::Cat { dst: 0, src: 2, w: 1 },
        "wcscat_s" | "wcsncat_s" => Imp::Cat { dst: 0, src: 2, w: 2 },
        "sprintf" => Imp::Format { dst: 0, fmt: 1, first: 2, w: 1 },
        "swprintf" if func == "_swprintf" => Imp::Format { dst: 0, fmt: 1, first: 2, w: 2 },
        "snprintf" | "sprintf_s" => Imp::Format { dst: 0, fmt: 2, first: 3, w: 1 },
        "snwprintf" | "swprintf_s" | "swprintf" => Imp::Format { dst: 0, fmt: 2, first: 3, w: 2 },
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_imports() {
        assert_eq!(of("CreateFileW"), Some(Imp::Sink { arg: 0, w: 2, filter: Filter::NotCreate(4) }));
        assert_eq!(of("GetPrivateProfileStringA"), Some(Imp::Sink { arg: 5, w: 1, filter: Filter::None }));
        assert_eq!(of("fopen"), Some(Imp::Sink { arg: 0, w: 1, filter: Filter::ReadMode(1) }));
        assert_eq!(of("lstrcatA"), Some(Imp::Cat { dst: 0, src: 1, w: 1 }));
        assert_eq!(of("_swprintf"), Some(Imp::Format { dst: 0, fmt: 1, first: 2, w: 2 }));
        assert_eq!(of("GetModuleFileNameW"), Some(Imp::Module { buf: 1 }));
        assert_eq!(of("WriteFile"), None);
        assert_eq!(of("CreateFileMappingA"), None);
    }
}
