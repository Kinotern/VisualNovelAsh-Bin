//! 测试用：样本游戏目录（只读，从不往里写）。环境变量 `VNAB_EAGLS_SAMPLES` 指向放样本的文件夹，
//! 里面每个含 exe 和 `*.idx` 的子目录（或再下一层的子目录）是一个游戏。

use std::path::PathBuf;

/// 放样本的文件夹。
pub fn root() -> PathBuf {
    let raw = std::env::var_os("VNAB_EAGLS_SAMPLES").expect("样本测试需要环境变量 VNAB_EAGLS_SAMPLES 指向 EAGLS 样本游戏目录");
    assert!(!raw.is_empty(), "VNAB_EAGLS_SAMPLES 不能为空");
    PathBuf::from(raw)
}

/// 全部样本游戏目录（按名字排序）。没有样本时测试直接报错。
pub fn games() -> Vec<PathBuf> {
    // 游戏可以直接放在样本文件夹里，也可以再分一层（按发行商分组）。
    let is_game = |p: &std::path::Path| !find(p, "idx").is_empty() && !find(p, "exe").is_empty();
    let mut out: Vec<PathBuf> = Vec::new();
    for p in std::fs::read_dir(root())
        .unwrap_or_else(|e| panic!("无法打开样本目录 {}（设 VNAB_EAGLS_SAMPLES）：{e}", root().display()))
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_dir())
    {
        if is_game(&p) {
            out.push(p);
        } else {
            out.extend(std::fs::read_dir(&p).into_iter().flatten().flatten().map(|e| e.path()).filter(|q| q.is_dir() && is_game(q)));
        }
    }
    out.sort();
    assert!(!out.is_empty(), "样本目录里没有游戏");
    out
}

/// 目录（含一层子目录，不进以点开头的）里扩展名是 `ext` 的文件。
pub fn find(dir: &std::path::Path, ext: &str) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let Ok(rd) = std::fs::read_dir(dir) else { return out };
    for p in rd.flatten().map(|e| e.path()) {
        let name = p.file_name().unwrap_or_default().to_string_lossy().into_owned();
        if p.is_dir() && !name.starts_with('.') {
            if let Ok(sub) = std::fs::read_dir(&p) {
                out.extend(sub.flatten().map(|e| e.path()).filter(|f| f.extension().is_some_and(|x| x.eq_ignore_ascii_case(ext))));
            }
        } else if p.extension().is_some_and(|x| x.eq_ignore_ascii_case(ext)) {
            out.push(p);
        }
    }
    out.sort();
    out
}

/// 测试输出用的唯一临时目录（`std::env::temp_dir()` 下，进程号 + 序号 + 时间），用完由调用方删除。
pub fn temp_dir(tag: &str) -> PathBuf {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos());
    let dir = std::env::temp_dir().join(format!("vnab-eagls-{tag}-{}-{n}-{t}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

/// 用完删除的临时目录。
pub struct TempDir(pub PathBuf);

impl TempDir {
    pub fn new(tag: &str) -> Self {
        Self(temp_dir(tag))
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}
