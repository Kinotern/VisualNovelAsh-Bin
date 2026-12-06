//! 跨游戏名字池：打开过的 KiriKiri 游戏里的真名（不是 Hxv4 的封包里的成员路径、Hxv4 游戏已认出的名字）自动汇在一起，
//! 恢复别的 Hxv4 游戏时拿来算哈希对。很多游戏用同一套素材、同一套系统脚本（`k2compat`、遮罩、界面零件），
//! 这一款游戏的数据里没写的名字，常在另一款里是真名。
//!
//! 池是本地缓存池里的一个文本（`cache/engine/krkr/names/pool.txt`），一行一个名字：文件名（叶名，不带 `/`）和目录（带结尾 `/`，
//! 每一级前缀都收）。只存名字，不存从哪个游戏来；打开游戏、恢复名字时顺手加，去重，先写临时文件再换上。

use std::collections::{BTreeSet, HashSet};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use rayon::prelude::*;

use crate::hxv4::{DOMAIN, directory_hash_with, file_hash_with};
use crate::xp3::Archive;

use super::Names;

/// 名字池。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Pool {
    names: BTreeSet<String>,
}

/// 池的位置：本地缓存池下的 `cache/engine/krkr/names/pool.txt`（测试里默认没有，见 [`super::dir`]）。
pub fn path() -> Result<Option<PathBuf>> {
    Ok(super::dir()?.map(|d| d.join("pool.txt")))
}

/// 能进池的名字：不空、不太长、没有控制字符。
fn fit(s: &str) -> bool {
    !s.is_empty() && s.len() <= 260 && !s.chars().any(char::is_control)
}

impl Pool {
    pub fn len(&self) -> usize {
        self.names.len()
    }

    pub fn is_empty(&self) -> bool {
        self.names.is_empty()
    }

    /// 读池；没有这个文件就是空的，别的读错报错。
    pub fn load(path: &Path) -> Result<Self> {
        let text = match std::fs::read_to_string(path) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(e) => return Err(e).with_context(|| trf!("无法读取名字池 {}", "cannot read the name pool {}", path.display())),
        };
        Ok(Self { names: text.lines().map(|l| l.trim_end_matches('\r')).filter(|l| fit(l)).map(str::to_owned).collect() })
    }

    /// 先写唯一临时文件再换上（别的进程/线程同时在读也读到完整的）。
    pub fn save(&self, path: &Path) -> Result<()> {
        let mut text = String::with_capacity(self.names.iter().map(|n| n.len() + 1).sum());
        for n in &self.names {
            text.push_str(n);
            text.push('\n');
        }
        vnab_kit::incremental::atomic_write(path, |tmp| crate::fsx::write(tmp, text.as_bytes()))
    }

    /// 一个目录（`a/b/`，结尾的 `/` 有没有都行）和它的每一级前缀。返回加了几个。
    pub fn add_dir(&mut self, dir: &str) -> usize {
        let dir = dir.replace('\\', "/");
        let dir = dir.trim_matches('/');
        let mut n = 0;
        for (i, _) in dir.match_indices('/').chain([(dir.len(), "")]) {
            let p = format!("{}/", dir.get(..i).unwrap_or_default());
            if p.len() > 1 && fit(&p) && self.names.insert(p) {
                n += 1;
            }
        }
        n
    }

    /// 一个文件名（叶名）。
    pub fn add_leaf(&mut self, leaf: &str) -> usize {
        usize::from(fit(leaf) && !leaf.contains('/') && self.names.insert(leaf.to_owned()))
    }

    /// 一个成员的路径：叶名和目录的每一级前缀。
    pub fn add_path(&mut self, path: &str) -> usize {
        let path = path.replace('\\', "/");
        match path.rsplit_once('/') {
            Some((dir, leaf)) => self.add_dir(dir) + self.add_leaf(leaf),
            None => self.add_leaf(&path),
        }
    }

    /// 另一个池的名字并进来。
    pub fn extend(&mut self, other: Self) -> usize {
        let before = self.len();
        self.names.extend(other.names);
        self.len() - before
    }

    /// 池里哈希匹配 `dirs`、`files` 的名字：(是不是目录, 名字)。文件名原样、小写各试一次；目录带结尾 `/`、不带，
    /// 原样、小写各试（同 [`super::candidates`] 的目录写法）。
    pub fn matches(&self, dirs: &HashSet<[u8; 8]>, files: &HashSet<[u8; 32]>) -> Vec<(bool, String)> {
        self.matches_with(dirs, files, &vnab_core::task::Task::silent())
    }

    pub(crate) fn matches_with(&self, dirs: &HashSet<[u8; 8]>, files: &HashSet<[u8; 32]>, task: &vnab_core::task::Task) -> Vec<(bool, String)> {
        self.matches_with_domain(dirs, files, DOMAIN, task)
    }

    pub(crate) fn matches_with_domain(
        &self, dirs: &HashSet<[u8; 8]>, files: &HashSet<[u8; 32]>, domain: &str, task: &vnab_core::task::Task,
    ) -> Vec<(bool, String)> {
        if (dirs.is_empty() && files.is_empty()) || task.is_cancelled() {
            return Vec::new();
        }
        let list: Vec<&String> = self.names.iter().collect();
        let mut out: Vec<(bool, String)> = list
            .par_iter()
            .flat_map_iter(|n| {
                let mut hits = Vec::new();
                if task.is_cancelled() {
                    return hits;
                }
                let lower = n.to_lowercase();
                let spellings = if lower == **n { vec![n.to_string()] } else { vec![n.to_string(), lower] };
                for s in spellings {
                    if let Some(d) = s.strip_suffix('/') {
                        if dirs.is_empty() {
                            continue;
                        }
                        for t in [s.clone(), d.to_owned()] {
                            if dirs.contains(&directory_hash_with(&t, domain)) {
                                hits.push((true, t));
                            }
                        }
                    } else if !files.is_empty() && files.contains(&file_hash_with(&s, domain)) {
                        hits.push((false, s));
                    }
                }
                hits
            })
            .collect();
        out.sort();
        out.dedup();
        out
    }
}

/// 一个游戏里能进池的真名：不是 Hxv4 的封包里的成员路径；Hxv4 封包认出的文件名、目录名。
pub fn gather<A: std::borrow::Borrow<Archive>>(archives: &[A], names: &Names) -> Pool {
    let mut p = Pool::default();
    for a in archives.iter().map(std::borrow::Borrow::borrow) {
        if a.is_hxv4() {
            continue;
        }
        for e in a.entries.iter().filter(|e| !e.notice) {
            p.add_path(&e.name);
        }
    }
    for n in names.files.values() {
        p.add_leaf(n);
    }
    for d in names.dirs.values() {
        p.add_dir(d);
    }
    p
}

/// 把这个游戏的真名并进 `path` 的池；有新的才写。返回（加了几个，池现在多大）。
pub fn remember<A: std::borrow::Borrow<Archive>>(archives: &[A], names: &Names, path: &Path) -> Result<(usize, usize)> {
    let mine = gather(archives, names);
    let mut pool = Pool::load(path)?;
    let added = pool.extend(mine);
    if added > 0 {
        pool.save(path)?;
    }
    Ok((added, pool.len()))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 叶名、目录的每一级前缀；去重；读写一样；别的读错报错，没有文件是空的。
    #[test]
    fn pool_merges_and_round_trips() {
        let t = crate::samples::TempDir::new("pool");
        let path = t.0.join("krkr_names").join("pool.txt");
        assert!(Pool::load(&path).unwrap().is_empty());
        let mut p = Pool::default();
        assert_eq!(p.add_path("image/mask/al_circle_01.png"), 3);
        assert_eq!(p.add_path("image\\mask\\al_circle_02.png"), 1);
        assert_eq!(p.add_path("k2compat_deskinfo.tjs"), 1);
        assert_eq!(p.add_dir("pg姉/pg110/"), 2);
        assert_eq!(p.add_leaf("a/b"), 0);
        assert_eq!(p.add_leaf("bad\u{1}"), 0);
        p.save(&path).unwrap();
        let q = Pool::load(&path).unwrap();
        assert_eq!(q, p);
        assert_eq!(q.len(), 7);
        let mut r = Pool::default();
        r.add_path("image/mask/al_circle_01.png");
        r.add_path("image/x.png");
        assert_eq!(r.extend(q), 4);
        assert!(std::fs::read_dir(path.parent().unwrap()).unwrap().count() == 1, "临时文件不留");
        assert!(Pool::load(t.0.as_path()).is_err(), "无法读取目录时应报错");
    }

    /// 文件名原样、小写；目录带 `/`、不带、小写；只要哈希匹配的。
    #[test]
    fn pool_matches_hashes() {
        use crate::hxv4::{directory_hash, file_hash};
        let mut p = Pool::default();
        p.add_path("Image/Mask/AL_Circle.png");
        p.add_path("other/none.png");
        let dirs: HashSet<[u8; 8]> = ["image/mask/", "image"].into_iter().map(directory_hash).collect();
        let files: HashSet<[u8; 32]> = ["al_circle.png"].into_iter().map(file_hash).collect();
        assert_eq!(p.matches(&dirs, &files), [(false, "al_circle.png".to_owned()), (true, "image".to_owned()), (true, "image/mask/".to_owned())]);
    }
}
