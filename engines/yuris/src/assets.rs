//! 虚拟路径：把全部封包（连同 `update*.ypf` 里的 update）和散文件看成一棵树，按引擎的规则找资源。
//!
//! - 路径先换成小写、`\`，折叠 `.`、`..`，开头的 `:` 表示从根算（555 版 exe 0x440664、0x40CEB8）；
//! - 同名时后装的 `update1..9.ypf` 里的是先装的那一份的 update（引擎用它），别的封包之间重名是错误 104150（0x464010）；
//! - 散文件和封包谁优先由 `yscfg.ybn` 决定（0x4404E9），没有它引擎启动不了（错误 104060）；
//! - 没写扩展名时按 `yscfg.ybn` 里的次序试（0x43F7C8）。

use std::collections::hash_map::Entry as MapEntry;
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use anyhow::{Context, Result, bail, ensure};
use rayon::prelude::*;
use vnab_core::encoding::Codepage;

use crate::game::{self, ext_of};
use crate::tables::{Config, IMAGE_EXTS, SOUND_EXTS, Table};
use crate::version::Version;
use crate::ypf::Archive;

/// 资源在哪。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Source {
    /// （第几个封包, 第几个成员）。
    Member(usize, usize),
    File(PathBuf),
}

/// 找资源时补哪类扩展名。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Media {
    Image,
    Sound,
    /// 名字必须写全。
    Any,
}

/// 规范化：小写、`\`、折叠 `.` 和 `..`。跑出根的返回 None。
pub fn normalize(path: &str) -> Option<String> {
    let path = path.strip_prefix(':').unwrap_or(path);
    let mut parts: Vec<&str> = Vec::new();
    for p in path.split(['/', '\\']) {
        match p {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            _ => parts.push(p),
        }
    }
    (!parts.is_empty()).then(|| parts.join("\\").to_ascii_lowercase())
}

/// 一个游戏的全部资源。
pub struct Assets {
    pub root: PathBuf,
    pub archives: Vec<Arc<Archive>>,
    /// 生效的：规范化的路径 → 封包成员。
    pub(crate) map: HashMap<String, (usize, usize)>,
    /// 倒排索引（仅存重名项）：规范化的路径 → 含有该成员的各 `(封包序号, 成员序号)`（按装入次序）。
    by_name: HashMap<String, Vec<(usize, usize)>>,
    /// update 成员与最早原版内容是否一致的缓存（`(封包序号, 成员序号) -> bool`）。
    same_as_base_cache: Mutex<HashMap<(usize, usize), bool>>,
    pub config: Config,
    pub(crate) config_version: u32,
    image_exts: Vec<&'static str>,
    sound_exts: Vec<&'static str>,
    pub loose_first: bool,
}

/// 引擎设置表。
const CONFIG: &str = "ysbin\\yscfg.ybn";

impl Assets {
    /// 打开游戏的全部封包（只读索引，多包并行打开）；有一个打不开就报错（引擎也启动不了）。
    pub fn open(root: &Path, work: &Path) -> Result<Self> {
        let paths = game::archives(root, Some(work))?;
        let archives: Vec<Arc<Archive>> = paths.par_iter().map(|p| Ok(Arc::new(Archive::open(p)?))).collect::<Result<_>>()?;
        Self::new(root, archives)
    }

    /// `archives` 已经按装入的次序排好（`update*` 在后）。
    pub fn new(root: &Path, archives: Vec<Arc<Archive>>) -> Result<Self> {
        let total: usize = archives.iter().map(|a| a.index.entries.len()).sum();
        let mut map: HashMap<String, (usize, usize)> = HashMap::with_capacity(total);
        let mut by_name: HashMap<String, Vec<(usize, usize)>> = HashMap::new();
        for (a, arc) in archives.iter().enumerate() {
            let update = game::update_rank(&arc.path) > 0;
            for (i, e) in arc.index.entries.iter().enumerate() {
                let n = normalize(e.path())
                    .with_context(|| trf!("{} 的成员名 {} 不是有效的路径", "{}: member name {} is not a valid path", arc.name(), e.path()))?;
                match map.entry(n) {
                    MapEntry::Vacant(v) => {
                        v.insert((a, i));
                    }
                    MapEntry::Occupied(mut o) => {
                        let (old_a, old_i) = *o.get();
                        ensure!(
                            update,
                            "{}",
                            trf!(
                                "{} 和 {} 里都有 {}（引擎的错误 104150：只有 update1–update9 可以重名）",
                                "{} and {} both have {} (engine error 104150: only update1-update9 may share names)",
                                archives.get(old_a).map(|x| x.name()).unwrap_or_default(),
                                arc.name(),
                                e.path()
                            )
                        );
                        o.insert((a, i));
                        let key = o.key().clone();
                        let list = by_name.entry(key).or_insert_with(|| vec![(old_a, old_i)]);
                        if list.last().map(|&(k, _)| k) != Some(a) {
                            list.push((a, i));
                        }
                    }
                }
            }
        }
        let mut s = Self {
            root: root.to_path_buf(),
            archives,
            map,
            by_name,
            same_as_base_cache: Mutex::new(HashMap::new()),
            config: Config::default(),
            config_version: 0,
            image_exts: Vec::new(),
            sound_exts: Vec::new(),
            loose_first: false,
        };
        // 读它的时候还不知道选项：先封包后散文件（选项都是 0 时的次序）。
        let release = s.map.contains_key(CONFIG);
        let raw = s.read(CONFIG)?;
        if raw.is_none()
            && !s.archives.is_empty()
            && s.archives.iter().all(|a| {
                a.index.version == crate::ypf::PATCH_VERSION
                    || (a.index.version == Version::MEDIA_ONLY
                        && game::file_name(&a.path).eq_ignore_ascii_case("cg.ypf")
                        && a.index.entries.iter().all(|e| IMAGE_EXTS.contains(&ext_of(e.path()).as_str())))
            })
        {
            s.image_exts = IMAGE_EXTS.to_vec();
            s.sound_exts = SOUND_EXTS.to_vec();
            return Ok(s);
        }
        let b = raw.with_context(|| trf!("游戏里没有 {CONFIG}（引擎的错误 104060）", "the game has no {CONFIG} (engine error 104060)"))?;
        let Table::Config { version, config } = Table::parse(&b, Codepage::Cp932).context(CONFIG)? else {
            bail!("{}", trf!("{CONFIG} 不是设置表", "{CONFIG} is not a configuration table"));
        };
        s.loose_first = config.loose_first_for(version, release)?;
        s.image_exts = config.image_exts()?;
        s.sound_exts = config.sound_exts()?;
        s.config = config;
        s.config_version = version;
        Ok(s)
    }

    pub(crate) fn archive_only(&self) -> bool {
        self.config_version == 0
    }

    pub(crate) fn loose_path(&self, n: &str) -> PathBuf {
        n.split('\\').fold(self.root.clone(), |p, s| p.join(s))
    }

    pub(crate) fn member_entry(&self, arc: usize, index: usize) -> Option<&crate::ypf::Entry> {
        self.archives.get(arc)?.index.entries.get(index)
    }

    fn loose(&self, n: &str) -> Option<Source> {
        let p = self.loose_path(n);
        p.is_file().then_some(Source::File(p))
    }

    /// 写全了名字的资源。
    pub fn find(&self, path: &str) -> Option<Source> {
        let n = normalize(path)?;
        let member = || self.map.get(&n).map(|&(a, i)| Source::Member(a, i));
        if self.loose_first { self.loose(&n).or_else(member) } else { member().or_else(|| self.loose(&n)) }
    }

    /// 可以不写扩展名的资源：返回（规范化的路径, 在哪）。
    pub fn locate(&self, path: &str, media: Media) -> Option<(String, Source)> {
        // 名字带这一类的扩展名的不再补（0x43F7C8 逐个比的就是这些）。
        let (exts, known): (&[&str], &[&str]) = match media {
            Media::Image => (&self.image_exts, &IMAGE_EXTS),
            Media::Sound => (&self.sound_exts, &SOUND_EXTS),
            Media::Any => (&[], &[]),
        };
        if media == Media::Any || known.contains(&ext_of(path).as_str()) {
            return self.find(path).and_then(|s| Some((normalize(path)?, s)));
        }
        if !self.loose_first {
            // 封包优先时先用内存索引查完全部候选扩展名，命中即免除多余磁盘 stat()。
            if let Some(hit) = exts.iter().find_map(|e| {
                let n = normalize(&format!("{path}.{e}"))?;
                self.map.get(&n).map(|&(a, i)| (n, Source::Member(a, i)))
            }) {
                return Some(hit);
            }
            return exts.iter().find_map(|e| {
                let n = normalize(&format!("{path}.{e}"))?;
                self.loose(&n).map(|s| (n, s))
            });
        }
        exts.iter().find_map(|e| {
            let p = format!("{path}.{e}");
            self.find(&p).and_then(|s| Some((normalize(&p)?, s)))
        })
    }

    pub fn read_source(&self, s: &Source) -> Result<Vec<u8>> {
        match s {
            Source::Member(a, i) => self.archives.get(*a).context(tr!("封包序号越界", "archive index out of range"))?.read(*i),
            Source::File(p) => crate::fsx::read(p),
        }
    }

    /// 读一个写全了名字的资源；没有是 None。
    pub fn read(&self, path: &str) -> Result<Option<Vec<u8>>> {
        self.find(path).map(|s| self.read_source(&s)).transpose()
    }

    /// 资源的出处（`cg.ypf\cg\ev\a.png` 这样；散文件是相对游戏目录的路径）。
    pub fn describe(&self, s: &Source) -> String {
        match s {
            Source::Member(a, i) => {
                let Some(arc) = self.archives.get(*a) else { return String::new() };
                format!("{}\\{}", arc.name(), arc.index.entries.get(*i).map_or("", |e| e.path()))
            }
            Source::File(p) => p.strip_prefix(&self.root).unwrap_or(p).display().to_string(),
        }
    }

    /// 生效的全部封包成员（按路径排序）。
    pub fn members(&self) -> BTreeMap<&str, (usize, usize)> {
        self.map.iter().map(|(n, v)| (n.as_str(), *v)).collect()
    }

    /// 一个成员有没有 update（后装的封包里有同名的，引擎用那一份）。
    pub fn shadowed(&self, arc: usize, index: usize) -> bool {
        self.update_of(arc, index).is_some()
    }

    /// 一个成员的 update：引擎实际用的同名成员所在的封包名；没有 update 是 None。
    pub fn update_of(&self, arc: usize, index: usize) -> Option<String> {
        let e = self.archives.get(arc).and_then(|a| a.index.entries.get(index))?;
        let (a, i) = normalize(e.path()).and_then(|n| self.map.get(&n).copied())?;
        if (a, i) == (arc, index) {
            return None;
        }
        self.archives.get(a).map(|x| x.name())
    }

    /// 生效的成员是哪些封包里同名成员的 update。
    pub fn overrides(&self, arc: usize, index: usize) -> Vec<String> {
        if self.by_name.is_empty() {
            return Vec::new();
        }
        let Some(n) = self.archives.get(arc).and_then(|a| a.index.entries.get(index)).and_then(|e| normalize(e.path())) else { return Vec::new() };
        if self.map.get(&n) != Some(&(arc, index)) {
            return Vec::new();
        }
        self.by_name.get(&n).into_iter().flatten().filter(|&&(k, _)| k != arc).filter_map(|&(k, _)| self.archives.get(k).map(|a| a.name())).collect()
    }

    /// 生效的成员所替换的最早（原版）同名成员：(封包下标, 成员下标, 封包名)。没有替换的是 None（O(1) 查找）。
    pub fn overridden_base(&self, arc: usize, index: usize) -> Option<(usize, usize, String)> {
        if self.by_name.is_empty() {
            return None;
        }
        let n = self.archives.get(arc).and_then(|a| a.index.entries.get(index)).and_then(|e| normalize(e.path()))?;
        if self.map.get(&n) != Some(&(arc, index)) {
            return None;
        }
        let &(old_arc, old_idx) = self.by_name.get(&n)?.iter().find(|&&(k, _)| k != arc)?;
        let a = self.archives.get(old_arc)?;
        Some((old_arc, old_idx, a.name()))
    }

    fn compute_same_as_base(&self, arc: usize, index: usize, oa: usize, oi: usize) -> bool {
        let (Some(a1), Some(a2)) = (self.archives.get(arc), self.archives.get(oa)) else {
            return false;
        };
        let (Ok(e1), Ok(e2)) = (a1.entry(index), a2.entry(oi)) else {
            return false;
        };
        if e1.size != e2.size {
            return false;
        }
        matches!((a1.read(index), a2.read(oi)), (Ok(b1), Ok(b2)) if b1 == b2)
    }

    /// 批量并行预计算一批成员的 `update_same_as_base` 结果并写入内存缓存，避免虚拟路径列目录时串行解压比对。
    pub fn prefetch_update_same_as_base(&self, members: &[(usize, usize)]) {
        if self.by_name.is_empty() || members.is_empty() {
            return;
        }
        let mut pending: Vec<(usize, usize, usize, usize)> = Vec::new();
        {
            let cache = self.same_as_base_cache.lock().unwrap_or_else(PoisonError::into_inner);
            let mut queued = std::collections::HashSet::new();
            for &(arc, index) in members {
                if cache.contains_key(&(arc, index)) {
                    continue;
                }
                if let Some((oa, oi, _)) = self.overridden_base(arc, index)
                    && queued.insert((arc, index))
                {
                    pending.push((arc, index, oa, oi));
                }
            }
        }
        if pending.is_empty() {
            return;
        }
        let computed: Vec<((usize, usize), bool)> =
            pending.into_par_iter().map(|(arc, index, oa, oi)| ((arc, index), self.compute_same_as_base(arc, index, oa, oi))).collect();
        let mut cache = self.same_as_base_cache.lock().unwrap_or_else(PoisonError::into_inner);
        for (k, same) in computed {
            cache.insert(k, same);
        }
    }

    /// 生效的 update 成员与被其替换的最早原版内容是否完全一致（结果按 `(arc, index)` 缓存）；非 update 返回 `None`。
    pub fn update_same_as_base(&self, arc: usize, index: usize) -> Option<bool> {
        let (oa, oi, _) = self.overridden_base(arc, index)?;
        if let Some(&hit) = self.same_as_base_cache.lock().unwrap_or_else(PoisonError::into_inner).get(&(arc, index)) {
            return Some(hit);
        }
        let same = self.compute_same_as_base(arc, index, oa, oi);
        self.same_as_base_cache.lock().unwrap_or_else(PoisonError::into_inner).insert((arc, index), same);
        Some(same)
    }

    /// 成员的原名（大小写、`\` 照封包）。
    pub fn member_path(&self, arc: usize, index: usize) -> String {
        self.archives.get(arc).and_then(|a| a.index.entries.get(index)).map(|e| e.path().to_owned()).unwrap_or_default()
    }

    /// `ysbin` 里的脚本：(编号, 在哪)，只列生效的（散文件也算）。
    pub fn scripts(&self) -> Result<Vec<(u32, Source)>> {
        let mut out: BTreeMap<u32, Source> = self.map.iter().filter_map(|(n, &(a, i))| Some((script_id(n)?, Source::Member(a, i)))).collect();
        for n in self.loose_names("ysbin")? {
            if let Some(id) = script_id(&n)
                && let Some(s) = self.find(&n)
            {
                out.insert(id, s);
            }
        }
        Ok(out.into_iter().collect())
    }

    /// 游戏目录的 `dir` 里（连同子目录）的散文件，规范化的路径；没有这个目录就没有。
    pub fn loose_names(&self, dir: &str) -> Result<Vec<String>> {
        let Some(n) = normalize(dir) else { return Ok(Vec::new()) };
        let mut out = Vec::new();
        let mut todo = vec![(n.split('\\').fold(self.root.clone(), |p, s| p.join(s)), n)];
        while let Some((p, n)) = todo.pop() {
            let rd = match std::fs::read_dir(&p) {
                Ok(rd) => rd,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                Err(e) => return Err(e).with_context(|| trf!("无法读取 {}", "cannot read {}", p.display())),
            };
            for e in rd {
                let e = e.with_context(|| p.display().to_string())?;
                let name = format!("{n}\\{}", e.file_name().to_string_lossy().to_ascii_lowercase());
                match e.file_type().with_context(|| name.clone())?.is_dir() {
                    true => todo.push((e.path(), name)),
                    false => out.push(name),
                }
            }
        }
        out.sort();
        Ok(out)
    }
}

/// `ysbin\yst00012.ybn` → 12（引擎的文件名格式 `ysbin\yst%05d.ybn`）。
pub fn script_id(path: &str) -> Option<u32> {
    let id = normalize(path)?;
    let id = id.strip_prefix("ysbin\\yst")?.strip_suffix(".ybn")?;
    (id.len() == 5 && id.bytes().all(|b| b.is_ascii_digit())).then(|| id.parse().ok())?
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use crate::ypf::create;

    /// 打一个封包；不是 update 的、没带设置表的补一个。
    pub fn pack(path: &Path, files: &[(&str, &[u8])]) {
        let mut list: Vec<(String, Vec<u8>, bool)> = files.iter().map(|(n, b)| ((*n).to_owned(), b.to_vec(), n.ends_with("ybn"))).collect();
        if game::file_name(path) == "a.ypf" {
            list.push((CONFIG.into(), config(0, [1, 2, 3, 4, 5, 6, 0, 0]), true));
        }
        create(&list, 0x1F4, false, path).unwrap();
    }

    pub fn config(loose: u32, image_order: [u8; 8]) -> Vec<u8> {
        let c = Config { image_order, sound_order: [1, 2, 0, 0], options: vec![0, 0, 0, 0, 0, 0, 0, loose, 0], ..Config::default() };
        Table::Config { version: 555, config: c }.build(Codepage::Cp932).unwrap()
    }

    #[test]
    fn paths_are_normalized() {
        assert_eq!(normalize("cg/BG/../EF/Ａ.png").unwrap(), "cg\\ef\\Ａ.png");
        assert_eq!(normalize(":/se/./a").unwrap(), "se\\a");
        assert!(normalize("../x").is_none() && normalize("/").is_none());
        assert_eq!(script_id("YSBIN/yst00012.ybn"), Some(12));
        assert!(script_id("ysbin\\yst12.ybn").is_none() && script_id("ysbin\\yst_list.ybn").is_none());
    }

    #[test]
    fn updates_and_loose_files_override() {
        let t = crate::samples::TempDir::new("assets");
        let pac = t.0.join("pac");
        let cfg = |loose: u32| config(loose, [6, 1, 0, 0, 0, 0, 0, 0]);
        pack(
            &pac.join("cg.ypf"),
            &[("cg\\a.png", b"old"), ("cg\\b.webp", b"webp"), ("cg\\b.png", b"png"), ("ysbin\\yscfg.ybn", &cfg(0)), ("ysbin\\yst00003.ybn", b"x")],
        );
        pack(&pac.join("update2.ypf"), &[("cg\\a.png", b"two")]);
        pack(&pac.join("update1.ypf"), &[("cg\\a.png", b"one")]);
        std::fs::create_dir_all(t.0.join("cg")).unwrap();
        std::fs::write(t.0.join("cg").join("a.png"), b"loose").unwrap();
        std::fs::write(t.0.join("cg").join("only.png"), b"only").unwrap();
        let a = Assets::open(&t.0, &t.0.join("workplace")).unwrap();
        assert_eq!(a.archives.iter().map(|x| x.name()).collect::<Vec<_>>(), ["cg.ypf", "update1.ypf", "update2.ypf"]);
        assert_eq!(a.read("CG/A.png").unwrap().unwrap(), b"two");
        assert!(a.shadowed(0, 0) && a.shadowed(1, 0) && !a.shadowed(2, 0));
        // 扩展名按设置里的次序补：webp 在前。
        assert_eq!(a.locate("cg/b", Media::Image).unwrap().0, "cg\\b.webp");
        assert_eq!(a.locate("cg/b.png", Media::Image).unwrap().0, "cg\\b.png");
        assert_eq!(a.locate("cg/only", Media::Image).unwrap().0, "cg\\only.png");
        assert!(a.locate("cg/b", Media::Sound).is_none() && a.locate("cg/none", Media::Image).is_none());
        assert_eq!(a.scripts().unwrap(), [(3, Source::Member(0, 4))]);
        // 名字带的是别的类的扩展名：照样补。
        assert!(a.locate("cg/a.png", Media::Sound).is_none());
        std::fs::create_dir_all(t.0.join("ysbin")).unwrap();
        std::fs::write(t.0.join("ysbin").join("yst00004.ybn"), b"y").unwrap();
        let loose = Source::File(t.0.join("ysbin").join("yst00004.ybn"));
        assert_eq!(a.scripts().unwrap(), [(3, Source::Member(0, 4)), (4, loose)]);
        assert_eq!(a.loose_names("cg/").unwrap(), ["cg\\a.png", "cg\\only.png"]);
        drop(a);
        // 设置成散文件优先。
        pack(&pac.join("update3.ypf"), &[("ysbin\\yscfg.ybn", &cfg(1))]);
        let a = Assets::open(&t.0, &t.0.join("workplace")).unwrap();
        assert_eq!(a.read("cg\\a.png").unwrap().unwrap(), b"loose");
    }
    /// 打不开的封包、不是 update 的重名、没有设置表：都报错。
    #[test]
    fn broken_games_are_refused() {
        let t = crate::samples::TempDir::new("assets-bad");
        let pac = t.0.join("pac");
        let open = || Assets::open(&t.0, &t.0.join("workplace")).map(|_| ());
        pack(&pac.join("b.ypf"), &[("x.png", b"1")]);
        assert!(open().is_err(), "没有设置表");
        pack(&pac.join("a.ypf"), &[("y.png", b"1")]);
        open().unwrap();
        pack(&pac.join("update1.ypf"), &[("x.png", b"2")]);
        open().unwrap();
        pack(&pac.join("c.ypf"), &[("X.PNG", b"1")]);
        assert!(open().is_err(), "重名");
        std::fs::remove_file(pac.join("c.ypf")).unwrap();
        std::fs::write(pac.join("d.ypf"), b"YPF\0\xf4\x01\0\0").unwrap();
        assert!(open().is_err(), "无法打开");
        // 没有 YPF 签名的，引擎也不理。
        std::fs::write(pac.join("d.ypf"), b"OCHK").unwrap();
        open().unwrap();
    }
}
