//! 测试用：样本游戏目录（只读，从不往游戏目录写东西）。
//!
//! 环境变量 `VNAB_CS_SAMPLES`：一个游戏目录，或放着若干游戏目录的文件夹（下一层里是游戏目录的都算）。
//! 输出只写到 [`temp_dir`] 给的临时目录，用完删掉。

use std::path::PathBuf;

use crate::int::{Archive, game_key};

/// 样本里的全部游戏目录（按名字排序）。没设环境变量时 panic（样本测试都是 `#[ignore]`）。
pub fn games() -> Vec<PathBuf> {
    let raw = std::env::var_os("VNAB_CS_SAMPLES").expect("样本测试需要环境变量 VNAB_CS_SAMPLES 指向 CatSystem2 样本游戏目录");
    let mut out = Vec::new();
    for p in std::env::split_paths(&raw).filter(|p| !p.as_os_str().is_empty()) {
        if crate::game::is_game_dir(&p).unwrap() {
            out.push(p);
            continue;
        }
        let mut subs: Vec<PathBuf> = std::fs::read_dir(&p)
            .map(|rd| rd.flatten().map(|e| e.path()).filter(|d| d.is_dir() && crate::game::is_game_dir(d).unwrap()).collect())
            .unwrap_or_default();
        subs.sort();
        out.extend(subs);
    }
    out.dedup();
    assert!(!out.is_empty(), "VNAB_CS_SAMPLES 未找到任何 CatSystem2 样本游戏目录");
    out
}

/// 首个样本游戏目录（用于单作封包测试）。
pub fn dir() -> PathBuf {
    games().into_iter().next().expect("VNAB_CS_SAMPLES 未找到样本游戏目录")
}

/// 映射并解析首个样本游戏的一个封包（名字用游戏 exe 推出的密钥解密）。
pub fn open(int_name: &str) -> (memmap2::Mmap, Archive) {
    let dir = dir();
    let path = dir.join(int_name);
    let file = std::fs::File::open(&path).unwrap_or_else(|e| panic!("无法打开 {}（设 VNAB_CS_SAMPLES）：{e}", path.display()));
    // SAFETY: test-only read-only mmap on sample archive.
    let map = unsafe { memmap2::Mmap::map(&file) }.unwrap_or_else(|e| panic!("映射 {} 失败：{e}", path.display()));
    let arc = Archive::parse(&map, game_key(&dir).unwrap()).unwrap_or_else(|e| panic!("解析 {} 失败：{e}", path.display()));
    (map, arc)
}

/// 封包里所有成员的名字（不读内容）。
pub fn names(int_name: &str) -> Vec<String> {
    open(int_name).1.entries.into_iter().map(|e| e.name).collect()
}

/// 封包里所有成员的（名字, 解密后的内容）。
pub fn members(int_name: &str) -> Vec<(String, Vec<u8>)> {
    let (map, arc) = open(int_name);
    (0..arc.entries.len())
        .map(|i| {
            let data = arc.read(&map, i).unwrap_or_else(|e| panic!("{int_name}: 读 {} 失败：{e}", arc.entries[i].name));
            (arc.entries[i].name.clone(), data)
        })
        .collect()
}

/// 按名字（不分大小写）取一个成员的内容。
pub fn member(int_name: &str, name: &str) -> Vec<u8> {
    let (map, arc) = open(int_name);
    let i = arc.entries.iter().position(|e| e.name.eq_ignore_ascii_case(name)).unwrap_or_else(|| panic!("{int_name} 里没有 {name}"));
    arc.read(&map, i).unwrap_or_else(|e| panic!("{int_name}: 读 {name} 失败：{e}"))
}

/// 唯一的临时目录（`%TEMP%\vnab-cs-<名字>-<进程>-<时刻>`），drop 时删掉。
pub struct TempDir(pub PathBuf);

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

pub fn temp_dir(name: &str) -> TempDir {
    let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos());
    let p = std::env::temp_dir().join(format!("vnab-cs-{name}-{}-{t}", std::process::id()));
    std::fs::create_dir_all(&p).unwrap();
    TempDir(p)
}
