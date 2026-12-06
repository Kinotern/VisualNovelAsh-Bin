//! 测试用：样本游戏目录（只读，从不往里写）。环境变量 `VNAB_YURIS_SAMPLES` 指向放样本的文件夹，
//! 里面每个有 `.ypf` 的目录（或者它的 `pac` 里有）是一个游戏，可以再分一层文件夹放。

use std::path::{Path, PathBuf};

pub fn root() -> PathBuf {
    let raw = std::env::var_os("VNAB_YURIS_SAMPLES").expect("样本测试需要环境变量 VNAB_YURIS_SAMPLES 指向 YU-RIS 样本游戏目录");
    assert!(!raw.is_empty(), "VNAB_YURIS_SAMPLES 不能为空");
    PathBuf::from(raw)
}

/// 全部样本游戏目录（按名字排序）。没有样本时测试直接报错。
pub fn games() -> Vec<PathBuf> {
    let dirs = |p: &Path| -> Vec<PathBuf> {
        std::fs::read_dir(p).into_iter().flatten().flatten().map(|e| e.path()).filter(|p| p.is_dir() && !crate::game::file_name(p).starts_with('.')).collect()
    };
    let top = dirs(&root());
    assert!(!top.is_empty(), "无法打开样本目录 {}（设 VNAB_YURIS_SAMPLES）", root().display());
    let (mut out, groups): (Vec<PathBuf>, Vec<PathBuf>) = top.into_iter().partition(|p| !archives(p).is_empty());
    out.extend(groups.iter().flat_map(|g| dirs(g)).filter(|p| !archives(p).is_empty()));
    out.sort();
    assert!(!out.is_empty(), "样本目录里没有游戏");
    out
}

/// 样本的读取编码：auto 试得出来就是 None（用 auto）；定不下来的测试里用 cp932，打印出来。
pub fn read(g: &crate::game::Game) -> Option<vnab_core::encoding::Codepage> {
    match g.encoding(None) {
        Ok(cp) => {
            println!("{}: auto → {}", g.root.display(), cp.name());
            None
        }
        Err(e) => {
            println!("{}: auto 定不下来，测试用 cp932：{e:#}", g.root.display());
            Some(vnab_core::encoding::Codepage::Cp932)
        }
    }
}

/// 资源浏览器的设置：读取编码同 [`read`]。
pub fn settings(g: &crate::game::Game) -> vnab_core::browse::EngineSettings {
    let mut s = vnab_core::browse::EngineSettings::new();
    if let Some(cp) = read(g) {
        s.insert(crate::browse::SET_READ_ENCODING.into(), cp.name().into());
    }
    s
}

/// 一个游戏的封包（开头是 `YPF\0` 的）。
pub fn archives(game: &Path) -> Vec<PathBuf> {
    crate::game::archives(game, None).unwrap()
}

/// 测试输出用的唯一临时目录，用完自动删除。
pub struct TempDir(pub PathBuf);

impl TempDir {
    pub fn new(tag: &str) -> Self {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos());
        let dir = std::env::temp_dir().join(format!("vnab-yuris-{tag}-{}-{n}-{t}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}
