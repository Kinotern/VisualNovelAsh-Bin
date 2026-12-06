//! 测试用：样本游戏目录（只读，从不往里写）。环境变量 `VNAB_KRKR_SAMPLES` 指向放样本的文件夹，
//! 里面（可以分几层文件夹放）直接有 XP3 的目录是一个游戏。

use std::path::{Path, PathBuf};

pub fn root() -> PathBuf {
    let raw = std::env::var_os("VNAB_KRKR_SAMPLES").expect("样本测试需要环境变量 VNAB_KRKR_SAMPLES 指向 KiriKiri 样本游戏目录");
    assert!(!raw.is_empty(), "VNAB_KRKR_SAMPLES 不能为空");
    PathBuf::from(raw)
}

fn children(p: &Path) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = std::fs::read_dir(p).into_iter().flatten().flatten().map(|e| e.path()).collect();
    v.sort();
    v
}

/// 全部样本游戏目录。没有样本时测试直接报错。
pub fn games() -> Vec<PathBuf> {
    fn walk(dir: &Path, depth: usize, out: &mut Vec<PathBuf>) {
        let list = children(dir);
        if depth > 0 && list.iter().any(|p| p.is_file() && crate::xp3::is_xp3(p)) {
            out.push(dir.to_path_buf());
            return;
        }
        if depth < 6 {
            let skip = |p: &Path| p.file_name().is_none_or(|n| n.to_string_lossy().starts_with(['.', '#']));
            list.iter().filter(|p| p.is_dir() && !skip(p)).for_each(|p| walk(p, depth + 1, out));
        }
    }
    let mut out = Vec::new();
    walk(&root(), 0, &mut out);
    assert!(!out.is_empty(), "样本目录 {} 里没有游戏（设 VNAB_KRKR_SAMPLES）", root().display());
    out
}

/// 一个游戏的封包：根目录和一层子目录里的。
pub fn archives(game: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for p in children(game) {
        if p.is_dir() {
            out.extend(children(&p).into_iter().filter(|p| p.is_file() && crate::xp3::is_xp3(p)));
        } else if crate::xp3::is_xp3(&p) {
            out.push(p);
        }
    }
    out
}

/// 测试输出用的唯一临时目录，用完自动删除。
pub struct TempDir(pub PathBuf);

impl TempDir {
    pub fn new(tag: &str) -> Self {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos());
        let dir = std::env::temp_dir().join(format!("vnab-krkr-{tag}-{}-{n}-{t}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}
