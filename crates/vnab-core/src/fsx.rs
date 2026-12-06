//! 文件写入。所有输出都经过这里：自动建目录，并拒绝写进受保护的游戏目录（`workplace` 除外）。

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::sync::RwLock;

use anyhow::{Context, Result, bail};

/// 受保护的目录。
static PROTECTED: RwLock<Vec<PathBuf>> = RwLock::new(Vec::new());

/// 把 `root` 标记为只读：之后写到它里面（`workplace` 子目录除外）一律报错。
/// `root` 规范化不了时退回词法绝对路径，不把错误永久写入全局表毒化其他目录。
pub fn protect(root: &Path) {
    let resolved = match resolve(root) {
        Ok(p) => p,
        Err(_) => match std::path::absolute(root) {
            Ok(p) => simplify(p),
            Err(_) => return,
        },
    };
    let mut list = PROTECTED.write().unwrap_or_else(std::sync::PoisonError::into_inner);
    if !list.contains(&resolved) {
        list.push(resolved);
    }
}

/// Windows 保留设备名（无论扩展名如何均不可用作文件名）。
const DEVICES: [&str; 22] = [
    "con", "prn", "aux", "nul", "com1", "com2", "com3", "com4", "com5", "com6", "com7", "com8", "com9", "lpt1", "lpt2", "lpt3", "lpt4", "lpt5", "lpt6", "lpt7",
    "lpt8", "lpt9",
];

/// 检查单个路径段能否安全用作跨平台（含 Windows）文件名：禁止 `< > : " | ? *` 和控制字符，
/// 禁止以点或空格结尾，禁止 Windows 保留设备名（含带扩展名形式如 `con.txt`）。
pub fn check_path_part(part: &str) -> Result<()> {
    let bad = part.chars().find(|c| matches!(c, '<' | '>' | ':' | '"' | '|' | '?' | '*') || c.is_control());
    let stem = part.split('.').next().unwrap_or_default().trim_end();
    let device = DEVICES.iter().any(|d| d.eq_ignore_ascii_case(stem));
    anyhow::ensure!(
        !part.is_empty() && bad.is_none() && !part.ends_with(['.', ' ']) && !device,
        "{}",
        trf!(
            "路径段 {part} 不能用作文件名（Windows 的文件名里不能有 < > : \" | ? * 和控制字符，不能以点或空格结尾，不能是设备名）",
            "path segment {part} is not a usable file name (a Windows file name cannot contain < > : \" | ? * or control characters, end in a dot or a space, or be a device name)"
        )
    );
    Ok(())
}

/// 检查 `/` 分隔的相对路径的每一段（[`check_path_part`]）。
pub fn check_rel_path(rel: &str) -> Result<()> {
    for part in rel.split('/') {
        check_path_part(part).with_context(|| trf!("路径 {rel} 不能用", "the path {rel} is not usable"))?;
    }
    Ok(())
}

/// 路径的 UTF-16 码元（Windows 上不经有损转换；别的系统是 UTF-8 字节）。
fn units(p: &OsStr) -> Vec<u32> {
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt as _;
        p.encode_wide().map(u32::from).collect()
    }
    #[cfg(not(windows))]
    {
        use std::os::unix::ffi::OsStrExt as _;
        p.as_bytes().iter().map(|&b| u32::from(b)).collect()
    }
}

fn from_units(u: &[u32]) -> OsString {
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStringExt as _;
        OsString::from_wide(&u.iter().map(|&c| c as u16).collect::<Vec<u16>>())
    }
    #[cfg(not(windows))]
    {
        use std::os::unix::ffi::OsStringExt as _;
        OsString::from_vec(u.iter().map(|&c| c as u8).collect())
    }
}

/// 去掉 `\\?\` 前缀（`\\?\UNC\` → `\\`），让规范化路径能与普通路径比较。按码元比，不经有损转换。
fn simplify(p: PathBuf) -> PathBuf {
    let u = units(p.as_os_str());
    let wide = |s: &str| s.chars().map(u32::from).collect::<Vec<u32>>();
    if let Some(rest) = u.strip_prefix(wide(r"\\?\UNC\").as_slice()) {
        PathBuf::from(from_units(&[wide(r"\\").as_slice(), rest].concat()))
    } else if let Some(rest) = u.strip_prefix(wide(r"\\?\").as_slice()) {
        PathBuf::from(from_units(rest))
    } else {
        p
    }
}

/// 规范化路径（解开 8.3 短名、联接点、`\\?\`）；目标可能还不存在，就规范化最近的已存在祖先，
/// 再按字面接上其余部分（`..` 回退、`.` 跳过）。只有“不存在”才往上一级找；拒绝访问等别的错误照报，
/// 不能当成没有（经过联接点的路径会绕过保护）。
fn resolve(path: &Path) -> Result<PathBuf> {
    use std::path::Component;
    let abs = std::path::absolute(path).with_context(|| trf!("{} 转不成绝对路径", "cannot make {} absolute", path.display()))?;
    let mut base = abs.as_path();
    let mut real = loop {
        match std::fs::canonicalize(base) {
            Ok(c) => break simplify(c),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(anyhow::Error::from(e).context(trf!("规范化不了 {}", "cannot resolve {}", base.display()))),
        }
        // 没有存在的祖先（盘符都不在）：就是这个绝对路径。
        let Some(parent) = base.parent() else { return Ok(simplify(abs)) };
        base = parent;
    };
    let rest = abs.strip_prefix(base).with_context(|| trf!("{} 不在 {} 下面", "{} is not under {}", abs.display(), base.display()))?;
    for c in rest.components() {
        match c {
            Component::ParentDir => {
                real.pop();
            }
            Component::Normal(n) => real.push(n),
            _ => {}
        }
    }
    Ok(real)
}

/// 比较用的形式：`/` 换成 `\`，按字符转小写（Windows 不分大小写），孤立的代理项原样留着。
fn folded(p: &Path) -> Vec<u32> {
    let u: Vec<u16> = units(p.as_os_str()).into_iter().map(|c| c as u16).collect();
    let mut out = Vec::with_capacity(u.len());
    for c in char::decode_utf16(u) {
        match c {
            Ok('/') => out.push(SEP),
            Ok(c) => out.extend(c.to_lowercase().map(u32::from)),
            Err(e) => out.push(u32::from(e.unpaired_surrogate())),
        }
    }
    while out.last() == Some(&SEP) {
        out.pop();
    }
    out
}

/// 路径分隔符反斜杠 `\` 的码点。
const SEP: u32 = 0x5C;

/// `target` 是 `root` 自己或在它下面。
fn within(target: &[u32], root: &[u32]) -> bool {
    target.strip_prefix(root).is_some_and(|rest| rest.is_empty() || rest.first() == Some(&SEP))
}

pub fn check_writable(path: &Path) -> Result<()> {
    let roots = PROTECTED.read().unwrap_or_else(std::sync::PoisonError::into_inner);
    if roots.is_empty() {
        return Ok(());
    }
    let target = folded(&resolve(path)?);
    for root in roots.iter() {
        let root = folded(root);
        let workplace = [root.as_slice(), &[SEP], &"workplace".chars().map(u32::from).collect::<Vec<_>>()].concat();
        if within(&target, &root) && !within(&target, &workplace) {
            bail!(
                "{}",
                trf!(
                    "拒绝写入游戏目录：{}（游戏目录只读，只能写到 workplace 或其他目录）",
                    "refusing to write into the game directory: {} (the game directory is read-only; write to the workplace or another directory)",
                    path.display()
                )
            );
        }
    }
    Ok(())
}

pub fn create_dir(dir: &Path) -> Result<()> {
    check_writable(dir)?;
    std::fs::create_dir_all(dir).with_context(|| trf!("无法创建目录 {}", "cannot create directory {}", dir.display()))
}

fn write_temp(path: &Path, data: &[u8]) -> Result<PathBuf> {
    use std::io::Write as _;
    use std::sync::atomic::{AtomicU64, Ordering};

    static SEQ: AtomicU64 = AtomicU64::new(0);
    check_writable(path)?;
    let parent = path.parent().filter(|p| !p.as_os_str().is_empty());
    if let Some(dir) = parent {
        std::fs::create_dir_all(dir).with_context(|| trf!("无法创建目录 {}", "cannot create directory {}", dir.display()))?;
    }
    let pid = std::process::id();
    let (mut file, tmp) = loop {
        let seq = SEQ.fetch_add(1, Ordering::Relaxed);
        let name = format!(".vnab-{pid}-{seq}.tmp");
        let tmp = parent.map_or_else(|| PathBuf::from(&name), |d| d.join(&name));
        match std::fs::OpenOptions::new().write(true).create_new(true).open(&tmp) {
            Ok(f) => break (f, tmp),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(anyhow::Error::from(e).context(trf!("无法写入 {}", "cannot write {}", path.display()))),
        }
    };
    if let Err(e) = file.write_all(data) {
        drop(file);
        let _ = std::fs::remove_file(&tmp);
        return Err(anyhow::Error::from(e).context(trf!("无法写入 {}", "cannot write {}", path.display())));
    }
    drop(file);
    Ok(tmp)
}

#[cfg(windows)]
fn move_file(src: &Path, dst: &Path, replace: bool) -> std::io::Result<()> {
    use std::os::windows::ffi::OsStrExt as _;
    use windows_sys::Win32::Storage::FileSystem::{MOVEFILE_REPLACE_EXISTING, MoveFileExW};

    let wide = |p: &Path| -> Vec<u16> { p.as_os_str().encode_wide().chain(std::iter::once(0)).collect() };
    let src_w = wide(src);
    let dst_w = wide(dst);
    let flags = if replace { MOVEFILE_REPLACE_EXISTING } else { 0 };
    // SAFETY: both slices are NUL-terminated UTF-16 paths valid for the duration of the call.
    let ok = unsafe { MoveFileExW(src_w.as_ptr(), dst_w.as_ptr(), flags) };
    if ok != 0 { Ok(()) } else { Err(std::io::Error::last_os_error()) }
}

#[cfg(not(windows))]
fn move_file(src: &Path, dst: &Path, replace: bool) -> std::io::Result<()> {
    if replace {
        std::fs::rename(src, dst)
    } else {
        std::fs::hard_link(src, dst)?;
        let _ = std::fs::remove_file(src);
        Ok(())
    }
}

/// 原子写入：先写入同目录唯一临时文件，写完后原子替换目标；任一步失败都清理临时文件。
pub fn write(path: &Path, data: &[u8]) -> Result<()> {
    let tmp = write_temp(path, data)?;
    if let Err(e) = move_file(&tmp, path, true) {
        let _ = std::fs::remove_file(&tmp);
        return Err(anyhow::Error::from(e).context(trf!("无法写入 {}", "cannot write {}", path.display())));
    }
    Ok(())
}

/// 仅当目标不存在时原子落盘，已存在绝不覆盖：写入成功返回 `Ok(true)`，目标已存在返回 `Ok(false)` 并删掉临时文件。
pub fn write_new(path: &Path, data: &[u8]) -> Result<bool> {
    let tmp = write_temp(path, data)?;
    match move_file(&tmp, path, false) {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists || matches!(e.raw_os_error(), Some(80 | 183)) => {
            let _ = std::fs::remove_file(&tmp);
            Ok(false)
        }
        Err(e) => {
            let _ = std::fs::remove_file(&tmp);
            Err(anyhow::Error::from(e).context(trf!("无法写入 {}", "cannot write {}", path.display())))
        }
    }
}

/// 流式原子写入：在目标同目录创建可读可写可定位的唯一临时文件交给 `f`，
/// `f` 成功后原子替换到 `path`；任一步失败均自动删除临时文件。
pub fn write_atomic_with<T>(path: &Path, f: impl FnOnce(&mut std::fs::File) -> Result<T>) -> Result<T> {
    use std::io::Write as _;
    use std::sync::atomic::{AtomicU64, Ordering};

    static STREAM_SEQ: AtomicU64 = AtomicU64::new(0);
    check_writable(path)?;
    let parent = path.parent().filter(|p| !p.as_os_str().is_empty());
    if let Some(dir) = parent {
        std::fs::create_dir_all(dir).with_context(|| trf!("无法创建目录 {}", "cannot create directory {}", dir.display()))?;
    }
    let pid = std::process::id();
    let (mut file, tmp) = loop {
        let seq = STREAM_SEQ.fetch_add(1, Ordering::Relaxed);
        let name = format!(".vnab-stream-{pid}-{seq}.tmp");
        let tmp = parent.map_or_else(|| PathBuf::from(&name), |d| d.join(&name));
        match std::fs::OpenOptions::new().read(true).write(true).create_new(true).open(&tmp) {
            Ok(f) => break (f, tmp),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(anyhow::Error::from(e).context(trf!("无法写入 {}", "cannot write {}", path.display()))),
        }
    };
    let out = match f(&mut file) {
        Ok(v) => v,
        Err(e) => {
            drop(file);
            let _ = std::fs::remove_file(&tmp);
            return Err(e);
        }
    };
    if let Err(e) = file.flush() {
        drop(file);
        let _ = std::fs::remove_file(&tmp);
        return Err(anyhow::Error::from(e).context(trf!("无法写入 {}", "cannot write {}", path.display())));
    }
    drop(file);
    if let Err(e) = move_file(&tmp, path, true) {
        let _ = std::fs::remove_file(&tmp);
        return Err(anyhow::Error::from(e).context(trf!("无法写入 {}", "cannot write {}", path.display())));
    }
    Ok(out)
}

/// 新建（覆盖）一个输出文件，用于大文件边生成边写；同样检查受保护目录、自动建目录。
pub fn create(path: &Path) -> Result<std::fs::File> {
    check_writable(path)?;
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent).with_context(|| trf!("无法创建目录 {}", "cannot create directory {}", parent.display()))?;
    }
    std::fs::File::create(path).with_context(|| trf!("无法写入 {}", "cannot write {}", path.display()))
}

pub fn read(path: &Path) -> Result<Vec<u8>> {
    std::fs::read(path).with_context(|| trf!("无法读取 {}", "cannot read {}", path.display()))
}

pub fn read_text(path: &Path) -> Result<String> {
    let bytes = read(path)?;
    let mut text = String::from_utf8(bytes).with_context(|| trf!("{} 不是 UTF-8 文本", "{} is not UTF-8 text", path.display()))?;
    if text.starts_with('\u{FEFF}') {
        text.drain(..'\u{FEFF}'.len_utf8());
    }
    Ok(text)
}

/// 配置目录 `%APPDATA%\vnab`。未设置 `APPDATA` 时直接报错（不回退到可能被清理的临时目录）。
pub fn settings_dir() -> Result<PathBuf> {
    let base = std::env::var_os("APPDATA")
        .with_context(|| tr!("未设置环境变量 APPDATA，无可用位置保存设置", "APPDATA is not set: there is nowhere to keep the settings"))?;
    Ok(PathBuf::from(base).join("vnab"))
}

/// 配置目录下的文件路径（浏览器、立绘查看器与界面语言共用）。
pub fn settings_file(name: &str) -> Result<PathBuf> {
    Ok(settings_dir()?.join(name))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compares_paths_by_their_units() {
        let f = |s: &str| folded(Path::new(s));
        assert!(within(&f("C:/Game/Data/x"), &f(r"c:\game")) && within(&f(r"C:\GAME\"), &f(r"c:\game")));
        assert!(!within(&f(r"c:\games\x"), &f(r"c:\game")));
        assert_eq!(simplify(PathBuf::from(r"\\?\UNC\srv\share\a")), PathBuf::from(r"\\srv\share\a"));
        assert_eq!(simplify(PathBuf::from(r"\\?\C:\a")), PathBuf::from(r"C:\a"));
        #[cfg(windows)]
        {
            use std::os::windows::ffi::OsStringExt as _;
            // 孤立代理项保持原码元：两个不同名称不会误判为相等。
            let a = PathBuf::from(OsString::from_wide(&[0x43, 0x3A, 0x5C, 0xD800]));
            let b = PathBuf::from(OsString::from_wide(&[0x43, 0x3A, 0x5C, 0xD801]));
            assert_ne!(folded(&a), folded(&b));
        }
    }

    #[test]
    fn protects_and_refuses() {
        let d = std::env::temp_dir().join(format!("vnab-fsx-{}", std::process::id()));
        std::fs::create_dir_all(d.join("workplace")).unwrap();
        protect(&d);
        assert!(check_writable(&d.join("a.txt")).is_err());
        assert!(check_writable(&d.join("sub").join("..").join("a.txt")).is_err());
        assert!(check_writable(&d.join("WORKPLACE").join("a.txt")).is_ok());
        assert!(check_writable(&d.with_extension("other").join("a.txt")).is_ok());
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn atomic_write_write_new_and_read_text() {
        let d = std::env::temp_dir().join(format!("vnab-fsx-atomic-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        let f = d.join("sub").join("a.txt");
        write(&f, b"hello").unwrap();
        assert_eq!(read_text(&f).unwrap(), "hello");
        write(&f, "\u{FEFF}world".as_bytes()).unwrap();
        assert_eq!(read_text(&f).unwrap(), "world");
        // write_new 仅在目标不存在时创建，绝不覆盖已有文件。
        let n = d.join("sub").join("new.txt");
        assert!(write_new(&n, b"first").unwrap());
        assert!(!write_new(&n, b"second").unwrap());
        assert_eq!(std::fs::read(&n).unwrap(), b"first");
        // 确认无残留临时文件。
        let entries: Vec<_> = std::fs::read_dir(d.join("sub")).unwrap().map(|e| e.unwrap().file_name()).collect();
        assert_eq!(entries.len(), 2, "{entries:?}");
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn protect_missing_path_does_not_poison_others() {
        let ghost = std::env::temp_dir().join(format!("vnab-fsx-missing-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&ghost);
        protect(&ghost);
        let ok = std::env::temp_dir().join(format!("vnab-fsx-ok-{}", std::process::id()));
        assert!(check_writable(&ok.join("x.txt")).is_ok());
    }

    #[test]
    fn path_part_validation() {
        for good in ["a.tlg.png", ".hidden", "背景_01.png", "スクリプト.ks"] {
            assert!(check_path_part(good).is_ok(), "{good}");
        }
        for bad in ["", ".", "..", "a<b", "a:b", "a*b", "a?b", "a|b", "a\"b", "a\x01b", "trail.", "trail ", "CON", "nul.txt", "COM1", "lpt9.png"] {
            assert!(check_path_part(bad).is_err(), "{bad}");
        }
        assert!(check_rel_path("cg/背景/a.tlg.png").is_ok());
        assert!(check_rel_path("cg/CON.png").is_err());
        assert!(check_rel_path("../a.png").is_err());
    }
}
