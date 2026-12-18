//! 引擎实际看到的资源：补丁包、散文件、类别的封包合并之后的样子。
//!
//! 引擎打开 `封包/成员` 时的次序（原版 cs2.exe，`0x4B83A0` 的模式 3）：
//!
//! 1. 补丁包 `update??.int`（0x40546E 枚举）：只看成员名，不管原来是哪个封包的；编号大的先（0x4B9FD0）。
//!    编号取文件名第 7、8 个字符里的数字（第 7 个不是数字就当 0）。
//! 2. 类别的散文件目录。
//! 3. 类别的封包。
//!
//! 启动配置 `startup.xml` 在枚举补丁包之前就读了，不受补丁包影响。
//!
//! 补丁包里新增的文件（哪个类别的封包里都没有同名的）：引擎只按成员名匹配，哪个类别都能引用到它，所以不归进某个类别，
//! 单独列在补丁包自己的名字下。

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use anyhow::{Context, Result, bail};
use rayon::prelude::*;
use vnab_core::Task;
use vnab_core::browse::{EngineLoc, Item, ItemKind, Loc, Tag};

use crate::browse::vfs::CsLoc;
use crate::game::{OpenInt, ext_of, file_name};
use crate::vpath::Table;

/// 比较用的成员名：小写、`\` 分隔。
pub fn normal(name: &str) -> String {
    name.replace('/', "\\").to_ascii_lowercase()
}

/// 补丁包的编号；不是补丁包的是 None。
pub fn patch_number(file: &str) -> Option<u32> {
    patch_number_for(file, "update")
}
fn patch_number_for(file: &str, prefix: &str) -> Option<u32> {
    let l = file.to_ascii_lowercase();
    let mid = l.strip_prefix(prefix)?.strip_suffix(".int")?.as_bytes();
    let &[a, b] = mid else { return None };
    let digit = |c: u8| c.is_ascii_digit().then(|| u32::from(c - b'0'));
    Some(match (digit(a), digit(b)) {
        (Some(a), Some(b)) => a * 10 + b,
        (Some(a), None) => a,
        _ => 0,
    })
}

/// 封包里的补丁包，编号大的在前。编号相同的先后由系统枚举文件的次序决定，说不准，报错。
pub fn patch_files(archives: &[PathBuf]) -> Result<Vec<String>> {
    patch_files_prefixed(archives, "update")
}
fn patch_files_prefixed(archives: &[PathBuf], prefix: &str) -> Result<Vec<String>> {
    let mut found: Vec<(u32, String)> = archives.iter().filter_map(|p| Some((patch_number_for(&file_name(p), prefix)?, file_name(p)))).collect();
    found.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    if let Some([a, b]) = found.array_windows::<2>().find(|[a, b]| a.0 == b.0) {
        bail!("{}", trf!("补丁包 {} 和 {} 的编号相同，无法区分先后", "update archives {} and {} have the same number; their order is undefined", a.1, b.1));
    }
    Ok(found.into_iter().map(|f| f.1).collect())
}

/// Use the same executable provenance as the verified INT key. The patched
/// runtime has a real cndate??.INT enumeration site; do not infer it from names.
pub fn patch_files_for(root: &Path, archives: &[PathBuf]) -> Result<Vec<String>> {
    if let Some((_, crate::int::KeySource::Exe(path))) = crate::int::game_key_source(root)? {
        if std::fs::metadata(&path)?.len() <= 64 << 20 {
            let bytes = std::fs::read(&path)?;
            let has = |s: &str| {
                let wide: Vec<_> = s.encode_utf16().flat_map(u16::to_le_bytes).collect();
                bytes.windows(s.len()).any(|w| w.eq_ignore_ascii_case(s.as_bytes())) || bytes.windows(wide.len()).any(|w| w.eq_ignore_ascii_case(&wide))
            };
            if has("cndate??.INT") && !has("update??.INT") {
                return patch_files_prefixed(archives, "cndate");
            }
        }
    }
    patch_files(archives)
}

/// 游戏的补丁包。
#[derive(Default)]
pub struct Patches {
    /// 编号大的在前。
    pub list: Vec<Arc<OpenInt>>,
    map: HashMap<String, (usize, usize)>,
}

impl Patches {
    /// 打开游戏的补丁包；有打不开的就报错（少一个就不是引擎看到的样子）。
    pub fn open(root: &Path) -> Result<Self> {
        let key = crate::int::game_key(root)?;
        let names = patch_files_for(root, &crate::game::archives(root)?)?;
        let list = names.par_iter().map(|n| OpenInt::open(&root.join(n), key).map(Arc::new)).collect::<Result<Vec<_>>>()?;
        Ok(Self::of(list))
    }

    pub fn of(list: Vec<Arc<OpenInt>>) -> Self {
        let mut map = HashMap::new();
        for (a, arc) in list.iter().enumerate() {
            for (i, e) in arc.archive.entries.iter().enumerate() {
                map.entry(normal(&e.name)).or_insert((a, i));
            }
        }
        Self { list, map }
    }

    /// 引擎会用的那一份。
    pub fn find(&self, member: &str) -> Option<(&Arc<OpenInt>, usize)> {
        let &(a, i) = self.map.get(&normal(member))?;
        Some((self.list.get(a)?, i))
    }

    /// 全部名字（每个只列引擎会用的那一份）。
    pub fn winners(&self) -> impl Iterator<Item = (&Arc<OpenInt>, usize)> {
        self.map.values().filter_map(|&(a, i)| Some((self.list.get(a)?, i)))
    }
}

/// 文件的来处。
#[derive(Clone)]
pub enum Src {
    Loose(PathBuf),
    Member(Arc<OpenInt>, usize),
}

impl Src {
    /// 给人看的位置。
    fn place(&self, root: &Path) -> String {
        match self {
            Src::Loose(p) => vnab_core::log::path(p, &[root]),
            Src::Member(a, _) => a.name(),
        }
    }

    pub fn loc(&self) -> Loc {
        match self {
            Src::Loose(p) => Loc::Path(p.clone()),
            Src::Member(arc, index) => CsLoc::Entry { arc: arc.clone(), index: *index }.loc(),
        }
    }

    fn size(&self) -> u64 {
        match self {
            Src::Loose(p) => std::fs::metadata(p).map_or(0, |m| m.len()),
            Src::Member(a, i) => a.archive.entries.get(*i).map_or(0, |e| u64::from(e.size)),
        }
    }

    pub fn read(&self) -> Result<Vec<u8>> {
        match self {
            Src::Loose(p) => crate::fsx::read(p),
            Src::Member(a, i) => a.read(*i),
        }
    }
}

/// 游戏里的一个文件：命名空间（类别名；补丁包新增的、不属于类别的是封包名）、成员名、来处。
#[derive(Clone)]
pub struct File {
    pub ns: String,
    pub name: String,
    pub src: Src,
    /// 不属于 startup.xml 类别的封包里的：引擎找不到它们。
    pub extra: bool,
    /// 补丁包里新增的。
    pub patch: bool,
    /// 它是谁的 update（同名、引擎不再用的那几份），按引擎本来的次序。
    pub over: Vec<Src>,
    /// 同一命名空间里有只差扩展名的文件：id 带上扩展名。
    keep_ext: bool,
}

impl File {
    /// Gallery-only loose image; does not create a native engine category.
    pub(crate) fn loose_gallery_image(path: PathBuf) -> Self {
        Self { ns: "root-images".into(), name: file_name(&path), src: Src::Loose(path), extra: true, patch: false, over: Vec::new(), keep_ext: false }
    }

    pub fn read(&self) -> Result<Vec<u8>> {
        self.src.read()
    }

    pub fn stem(&self) -> String {
        let base = self.name.rsplit(['\\', '/']).next().unwrap_or(&self.name);
        base.rsplit_once('.').map_or(base, |(s, _)| s).to_owned()
    }

    /// 稳定 id：`命名空间/名字`（去扩展名，子目录保留）；有只差扩展名的文件时带扩展名，保证不重。
    pub fn id(&self) -> String {
        let name = self.name.replace('\\', "/");
        let stem = if self.keep_ext { name.as_str() } else { name.rsplit_once('.').map_or(name.as_str(), |(s, _)| s) };
        vnab_core::port::logical(&format!("{}/{stem}", self.ns.to_lowercase()))
    }

    /// 给人看的位置。
    pub fn place(&self, root: &Path) -> String {
        self.src.place(root)
    }

    pub fn source(&self) -> String {
        match &self.src {
            Src::Loose(p) => p.display().to_string(),
            Src::Member(a, i) => format!("{}:{}", a.name(), a.archive.entries.get(*i).map_or("", |e| e.name.as_str())),
        }
    }

    pub fn ext(&self) -> String {
        ext_of(&self.name)
    }
}

/// 文件名去掉扩展名。
fn stem(name: &str) -> String {
    name.rsplit_once('.').map_or(name, |(s, _)| s).to_owned()
}

/// 合并之后的全部文件。
pub struct Merged {
    pub root: PathBuf,
    pub files: Vec<File>,
    /// 补丁包名（小写），编号大的在前。
    pub patches: Vec<String>,
    /// 已打开的补丁包（复用给引用表，免得重开）。
    pub patch_archives: Vec<Arc<OpenInt>>,
    /// 位置键（小写）→ 胜出文件下标（O(1) 查 notes）。
    by_src: HashMap<String, usize>,
    /// 被 update 的位置键（小写）→ 胜出文件下标。
    by_over: HashMap<String, usize>,
    /// 规范化成员名 → 第一个胜出文件下标（低编号补丁包查 update 用）。
    by_name: HashMap<String, usize>,
    /// 胜出位置键（小写）→ 是否与最早被覆盖的原版内容逐字节一致（按需惰性缓存）。
    same_as_base_cache: Mutex<HashMap<String, bool>>,
    /// 已合并进虚拟树的 `.int` 封包路径键（小写规范化），用于在虚拟路径下浏览子目录时去重。
    merged_archives: HashSet<String>,
}

fn src_key(src: &Src) -> String {
    match src {
        Src::Loose(p) => p.display().to_string().to_lowercase(),
        Src::Member(a, i) => format!("{}#{i}", a.path.display()).to_lowercase(),
    }
}

fn path_key(p: &Path) -> String {
    let clean: PathBuf = p.components().filter(|c| !matches!(c, std::path::Component::CurDir)).collect();
    clean.to_string_lossy().replace('/', "\\").trim_end_matches('\\').to_lowercase()
}

fn loc_key(loc: &Loc) -> String {
    match loc {
        Loc::Path(p) => p.display().to_string().to_lowercase(),
        Loc::Engine(_) => match loc.engine::<CsLoc>() {
            Some(CsLoc::Entry { arc, index }) => format!("{}#{index}", arc.path.display()).to_lowercase(),
            _ => loc.key().to_lowercase(),
        },
    }
}

impl Merged {
    /// startup.xml 用到的类别（补丁 → 散文件 → 封包），再是不属于任何类别的封包，再是补丁包里新增的。
    /// 有打不开的封包、读不了的目录就报错。
    pub fn build(root: &Path, table: &Table, task: &Task) -> Result<Self> {
        Self::build_with(root, table, task, |p, key| {
            let mut a = OpenInt::open(p, key)?;
            a.owner = Some(root.to_path_buf());
            Ok(Arc::new(a))
        })
    }

    /// 同 [`build`](Self::build)，但通过自定义打开函数复用已缓存的 `.int` 封包并并行打开未缓存的封包。
    pub fn build_with<F>(root: &Path, table: &Table, task: &Task, open: F) -> Result<Self>
    where
        F: Fn(&Path, Option<crate::int::NameKey>) -> Result<Arc<OpenInt>> + Sync,
    {
        let key = crate::int::game_key(root)?;
        let loose_ints = crate::game::archives(root)?;
        let patch_names = patch_files_for(root, &loose_ints)?;
        let used: Vec<_> = table.used(|p| !p.is_empty() && root.join(p).exists()).collect();
        let archive_refs: Vec<Vec<(String, PathBuf)>> = used.iter().map(|c| crate::game::category_archives(root, c)).collect::<Result<_>>()?;

        // 收集所有要打开的 .int 路径并去重，使用 rayon 并行打开以缩短启动/建表耗时。
        let mut to_open: Vec<(String, PathBuf)> = Vec::new();
        let mut queued: BTreeSet<String> = BTreeSet::new();
        let mut queue_path = |p: PathBuf| {
            let k = path_key(&p);
            if queued.insert(k.clone()) {
                to_open.push((k, p));
            }
        };
        for n in &patch_names {
            queue_path(root.join(n));
        }
        for refs in &archive_refs {
            for (_, int) in refs {
                queue_path(int.clone());
            }
        }
        for p in &loose_ints {
            queue_path(p.clone());
        }

        task.stage(tr!("读封包索引", "Reading archive indexes"), to_open.len() as u64);
        let opened: HashMap<String, Arc<OpenInt>> = to_open
            .par_iter()
            .map(|(k, p)| {
                task.check()?;
                let a = open(p, key)?;
                task.advance(1);
                Ok((k.clone(), a))
            })
            .collect::<Result<_>>()?;

        let patch_list: Vec<Arc<OpenInt>> = patch_names
            .iter()
            .map(|n| opened.get(&path_key(&root.join(n))).cloned().with_context(|| trf!("无法打开 {}", "Cannot open {}", n)))
            .collect::<Result<_>>()?;
        let patches = Patches::of(patch_list);

        let mut out: Vec<File> = Vec::new();
        let mut used_ints: BTreeSet<String> = patches.list.iter().map(|a| a.name().to_lowercase()).collect();
        let mut used_names: BTreeSet<String> = BTreeSet::new();
        let mut put = |ns: &str, name: &str, patch_name: &str, list: Vec<Src>, extra: bool| {
            let patch = patches.find(patch_name).map(|(a, i)| Src::Member(a.clone(), i));
            used_names.insert(normal(patch_name));
            let mut all = patch.into_iter().chain(list);
            let Some(src) = all.next() else { return };
            out.push(File { ns: ns.to_owned(), name: name.to_owned(), src, extra, patch: false, over: all.collect(), keep_ext: false });
        };

        for (c, refs) in used.into_iter().zip(archive_refs) {
            task.check()?;
            let mut names: BTreeMap<String, (String, String, Vec<Src>)> = BTreeMap::new();
            let mut order: Vec<String> = Vec::new();
            let mut add = |name: String, patch_name: String, src: Src| {
                let k = normal(&name);
                let e = names.entry(k.clone()).or_insert_with(|| {
                    order.push(k);
                    (name, patch_name.clone(), Vec::new())
                });
                if matches!(&src, Src::Member(..)) {
                    e.1 = patch_name;
                }
                e.2.push(src);
            };
            let dir = root.join(&c.dir);
            if !c.dir.is_empty() && dir.is_dir() {
                let prefix = format!("{}:", c.name);
                for p in crate::game::walk(&dir)? {
                    // 子目录可能是别的类别的（sound 与 sound\a）：只留归这个类别的。
                    let mine = p.strip_prefix(root).ok().and_then(|r| table.name_of_loose(&r.to_string_lossy())).is_some_and(|v| v.starts_with(&prefix));
                    if mine {
                        let name = crate::game::member_name(&dir, &p);
                        add(name.clone(), name, Src::Loose(p));
                    }
                }
            }
            for (prefix, int) in refs {
                if let Some(a) = opened.get(&path_key(&int)) {
                    used_ints.insert(a.name().to_lowercase());
                    for (i, e) in a.archive.entries.iter().enumerate() {
                        add(format!("{prefix}{}", e.name), e.name.clone(), Src::Member(a.clone(), i));
                    }
                }
            }
            for k in order {
                if let Some((name, patch_name, list)) = names.remove(&k) {
                    put(&c.name, &name, &patch_name, list, false);
                }
            }
        }
        for p in loose_ints {
            task.check()?;
            let name = file_name(&p);
            if used_ints.contains(&name.to_lowercase()) {
                continue;
            }
            let Some(a) = opened.get(&path_key(&p)) else { continue };
            let ns = stem(&name);
            for (i, e) in a.archive.entries.iter().enumerate() {
                put(&ns, &e.name, &e.name, vec![Src::Member(a.clone(), i)], true);
            }
        }
        // 补丁包里新增的。
        let mut fresh: Vec<(String, Arc<OpenInt>, usize)> = Vec::new();
        for (a, i) in patches.winners() {
            let name = a.archive.entries.get(i).context("member")?.name.clone();
            if !used_names.contains(&normal(&name)) {
                fresh.push((name, a.clone(), i));
            }
        }
        fresh.sort_by_key(|f| normal(&f.0));
        for (name, a, i) in fresh {
            out.push(File { ns: stem(&a.name()), name, src: Src::Member(a, i), extra: false, patch: true, over: Vec::new(), keep_ext: false });
        }
        // 只差扩展名的：id 带扩展名。
        let mut ids: HashMap<String, usize> = HashMap::new();
        for f in &out {
            *ids.entry(f.id().to_lowercase()).or_default() += 1;
        }
        for f in &mut out {
            f.keep_ext = ids.get(&f.id().to_lowercase()).is_some_and(|&n| n > 1);
        }
        let mut by_src = HashMap::with_capacity(out.len());
        let mut by_over = HashMap::new();
        let mut by_name = HashMap::with_capacity(out.len());
        for (idx, f) in out.iter().enumerate() {
            by_src.entry(src_key(&f.src)).or_insert(idx);
            for o in &f.over {
                by_over.entry(src_key(o)).or_insert(idx);
            }
            by_name.entry(normal(&f.name)).or_insert(idx);
        }
        let patch_names = patches.list.iter().map(|a| a.name().to_lowercase()).collect();
        let merged_archives: HashSet<String> = opened.keys().cloned().collect();
        Ok(Self {
            root: root.to_path_buf(),
            files: out,
            patches: patch_names,
            patch_archives: patches.list,
            by_src,
            by_over,
            by_name,
            same_as_base_cache: Mutex::default(),
            merged_archives,
        })
    }

    /// 该磁盘路径是否是已合并进虚拟树的 `.int` 封包。
    pub fn is_merged_archive(&self, path: &Path) -> bool {
        self.merged_archives.contains(&path_key(path))
    }

    /// 若 `loc` 替换了早期/原版同名文件，返回最早被替换的那一份位置和显示来源名。
    pub fn overridden_base(&self, loc: &Loc) -> Option<(Loc, String)> {
        let idx = *self.by_src.get(&loc_key(loc))?;
        let base = self.files.get(idx)?.over.last()?;
        Some((base.loc(), base.place(&self.root)))
    }

    fn compute_same_as_base(src: &Src, base: &Src) -> bool {
        if src.size() != base.size() {
            return false;
        }
        match (src.read(), base.read()) {
            (Ok(a), Ok(b)) => a == b,
            _ => false,
        }
    }

    /// 批量并行预计算一批位置的 `update_same_as_base` 结果并写入内存缓存，避免列表打标时串行读取比对。
    pub fn prefetch_update_same_as_base(&self, locs: &[&Loc]) {
        let mut pending: Vec<(String, usize)> = Vec::new();
        {
            let cache = self.same_as_base_cache.lock().unwrap_or_else(PoisonError::into_inner);
            let mut queued = std::collections::HashSet::new();
            for loc in locs {
                let k = loc_key(loc);
                if cache.contains_key(&k) {
                    continue;
                }
                if let Some(&idx) = self.by_src.get(&k)
                    && self.files.get(idx).is_some_and(|f| !f.over.is_empty())
                    && queued.insert(k.clone())
                {
                    pending.push((k, idx));
                }
            }
        }
        if pending.is_empty() {
            return;
        }
        let computed: Vec<(String, bool)> = pending
            .into_par_iter()
            .map(|(k, idx)| {
                let same = self.files.get(idx).and_then(|f| f.over.last().map(|base| Self::compute_same_as_base(&f.src, base))).unwrap_or(false);
                (k, same)
            })
            .collect();
        let mut cache = self.same_as_base_cache.lock().unwrap_or_else(PoisonError::into_inner);
        for (k, same) in computed {
            cache.insert(k, same);
        }
    }

    /// 若 `loc` 覆盖了原版同名成员，判断当前生效份与最早原版内容是否逐字节一致（按位置缓存；大小不同 O(1) 返回 `false`）。
    pub fn update_same_as_base(&self, loc: &Loc) -> Option<bool> {
        let k = loc_key(loc);
        let idx = *self.by_src.get(&k)?;
        let f = self.files.get(idx)?;
        let base = f.over.last()?;
        if let Some(&cached) = self.same_as_base_cache.lock().unwrap_or_else(PoisonError::into_inner).get(&k) {
            return Some(cached);
        }
        let same = Self::compute_same_as_base(&f.src, base);
        self.same_as_base_cache.lock().unwrap_or_else(PoisonError::into_inner).insert(k, same);
        Some(same)
    }

    /// 一个位置是别人的 update 还是有 update：给预览的说明。
    pub fn notes(&self, loc: &Loc) -> Vec<String> {
        let k = loc_key(loc);
        if let Some(&idx) = self.by_src.get(&k) {
            let f = &self.files[idx];
            let mut chain: Vec<String> = f.over.iter().rev().map(|s| s.place(&self.root)).collect();
            return if chain.is_empty() {
                Vec::new()
            } else {
                chain.push(f.src.place(&self.root));
                vec![vnab_core::browse::prop("update", chain.join(" → "))]
            };
        }
        if let Some(&idx) = self.by_over.get(&k) {
            let f = &self.files[idx];
            let place = f.src.place(&self.root);
            let cur = f.over.iter().find(|s| loc_key(&s.loc()) == k).map(|s| s.place(&self.root));
            let text = cur.map_or_else(|| place.clone(), |c| format!("{c} → {place}"));
            return vec![vnab_core::browse::prop("update", text)];
        }
        // 低编号补丁包里的、在高编号补丁包里有 update 的。
        if let Some(CsLoc::Entry { arc, index }) = loc.engine::<CsLoc>()
            && self.patches.contains(&arc.name().to_lowercase())
            && let Some(e) = arc.archive.entries.get(*index)
            && let Some(&idx) = self.by_name.get(&normal(&e.name))
        {
            let place = self.files[idx].src.place(&self.root);
            return vec![vnab_core::browse::prop("update", format!("{} → {place}", arc.name()))];
        }
        Vec::new()
    }

    /// 一个目录里的东西：`dir` 是 `命名空间` 或 `命名空间\子目录`，空 = 全部命名空间。
    pub fn items(self: &Arc<Self>, dir: &str) -> Vec<Item> {
        let mut dirs: Vec<(String, String, u64, usize)> = Vec::new();
        let mut dir_index: HashMap<String, usize> = HashMap::new();
        let mut files: Vec<Item> = Vec::new();
        for f in &self.files {
            let full = format!("{}\\{}", f.ns, f.name.replace('/', "\\"));
            let rest = if dir.is_empty() { Some(full.as_str()) } else { full.strip_prefix(dir).and_then(|r| r.strip_prefix('\\')) };
            let Some(rest) = rest else { continue };
            match rest.split_once('\\') {
                Some((head, _)) => {
                    let size = f.src.size();
                    if let Some(&idx) = dir_index.get(head) {
                        dirs[idx].2 += size;
                        dirs[idx].3 += 1;
                    } else {
                        let idx = dirs.len();
                        dir_index.insert(head.to_owned(), idx);
                        dirs.push((head.to_owned(), if dir.is_empty() { head.to_owned() } else { format!("{dir}\\{head}") }, size, 1));
                    }
                }
                None => {
                    files.push(Item {
                        name: rest.to_owned(),
                        kind: ItemKind::File,
                        size: f.src.size(),
                        count: None,
                        time: 0,
                        loc: f.src.loc(),
                        tag: Tag::default(),
                    });
                }
            }
        }
        files.sort_by_key(|i| i.name.to_lowercase());
        let dirs = dirs.into_iter().map(|(name, dir, size, count)| Item {
            name,
            kind: ItemKind::Group,
            size,
            count: Some(count),
            time: 0,
            loc: Loc::Engine(Arc::new(MergedLoc { merged: self.clone(), dir })),
            tag: Tag::default(),
        });
        dirs.chain(files).collect()
    }
}

/// 合并视图里的目录（空 = 根）。
pub struct MergedLoc {
    pub merged: Arc<Merged>,
    pub dir: String,
}

impl EngineLoc for MergedLoc {
    fn key(&self) -> String {
        format!("{}|merged|{}", self.merged.root.display(), self.dir)
    }

    fn name(&self) -> String {
        if self.dir.is_empty() { tr!("虚拟路径", "virtual paths").to_owned() } else { self.dir.clone() }
    }

    fn file_name(&self) -> String {
        self.dir.rsplit('\\').next().unwrap_or_default().to_owned()
    }

    fn is_container(&self) -> bool {
        true
    }

    fn game_root(&self) -> Option<PathBuf> {
        Some(self.merged.root.clone())
    }

    fn read(&self) -> Result<Vec<u8>> {
        anyhow::bail!("{}", tr!("这是目录", "This is a folder"))
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn patch_numbers() {
        for (n, want) in [("update01.int", Some(1)), ("UPDATE23.INT", Some(23)), ("update9x.int", Some(9)), ("updatexx.int", Some(0))] {
            assert_eq!(patch_number(n), want, "{n}");
        }
        for n in ["update.int", "update001.int", "image.int", "update01.ypf"] {
            assert_eq!(patch_number(n), None, "{n}");
        }
        let list = |n: &[&str]| patch_files(&n.iter().map(PathBuf::from).collect::<Vec<_>>());
        assert_eq!(list(&["a.int", "update01.int", "update12.int"]).unwrap(), ["update12.int", "update01.int"]);
        assert!(list(&["update0x.int", "updatexx.int"]).is_err(), "编号相同");
    }

    /// 补丁包新增的单独列；只差扩展名的 id 带扩展名，不重。
    #[test]
    fn patch_additions_and_unique_ids() {
        let tmp = crate::samples::temp_dir("merged");
        let kif = |m: &[&str]| {
            let m: Vec<(String, Vec<u8>)> = m.iter().map(|n| ((*n).to_owned(), n.as_bytes().to_vec())).collect();
            crate::int::Archive::build(&m, crate::int::Layout::Plain, None).unwrap()
        };
        let xml = "<INT><int00><name>image</name><int>image.int</int><ext>hg3</ext><dir>image</dir></int00></INT>";
        std::fs::write(tmp.0.join("image.int"), kif(&["a.hg3", "a.png", "b.hg3"])).unwrap();
        std::fs::write(tmp.0.join("other.int"), kif(&["a.hg3"])).unwrap();
        std::fs::write(tmp.0.join("update01.int"), kif(&["b.hg3", "new.hg3"])).unwrap();
        let table = Table::parse(xml.as_bytes()).unwrap();
        let m = Merged::build(&tmp.0, &table, &Task::silent()).unwrap();
        let mut got: Vec<(String, bool, bool)> = m.files.iter().map(|f| (f.id(), f.extra, f.patch)).collect();
        got.sort();
        let want =
            [("image/a.hg3", false, false), ("image/a.png", false, false), ("image/b", false, false), ("other/a", true, false), ("update01/new", false, true)];
        assert_eq!(got, want.map(|(i, e, p)| (i.to_owned(), e, p)));
        let b = m.files.iter().find(|f| f.name == "b.hg3").unwrap();
        assert!(matches!(&b.src, Src::Member(a, _) if a.name() == "update01.int") && b.over.len() == 1);
        std::fs::write(tmp.0.join("bad.int"), b"KIF\0\xff\xff\0\0").unwrap();
        assert!(Merged::build(&tmp.0, &table, &Task::silent()).is_err(), "无法打开的封包要报错");
    }

    #[test]
    fn list_file_mounts_multiple_archives_under_category_subdirs() {
        let tmp = crate::samples::temp_dir("merged-list");
        let kif = |members: &[(&str, &[u8])]| {
            let members: Vec<(String, Vec<u8>)> = members.iter().map(|(name, data)| ((*name).to_owned(), data.to_vec())).collect();
            crate::int::Archive::build(&members, crate::int::Layout::Plain, None).unwrap()
        };
        std::fs::write(tmp.0.join("image.lst"), b"image\\bgimage/image_bg.int\r\nimage\\evimage/image_ev.int\r\n").unwrap();
        std::fs::write(tmp.0.join("image_bg.int"), kif(&[("bg.hg3", b"base")])).unwrap();
        std::fs::write(tmp.0.join("image_ev.int"), kif(&[("ev.hg3", b"base")])).unwrap();
        std::fs::write(tmp.0.join("update01.int"), kif(&[("bg.hg3", b"patch")])).unwrap();
        std::fs::create_dir_all(tmp.0.join("image").join("evimage")).unwrap();
        std::fs::write(tmp.0.join("image").join("evimage").join("ev.hg3"), b"loose").unwrap();
        let table = Table::parse(b"<INT><int00><name>image</name><int>image.lst</int><ext>hg3</ext><dir>image</dir></int00></INT>").unwrap();
        let merged = Merged::build(&tmp.0, &table, &Task::silent()).unwrap();
        assert_eq!(merged.files.len(), 2);
        let bg = merged.files.iter().find(|f| f.id() == "image/bgimage/bg").unwrap();
        assert!(matches!(&bg.src, Src::Member(arc, _) if arc.name() == "update01.int"));
        let ev = merged.files.iter().find(|f| f.id() == "image/evimage/ev").unwrap();
        assert!(matches!(&ev.src, Src::Loose(_)));
        assert!(merged.is_merged_archive(&tmp.0.join("image_bg.int")));
        assert!(merged.is_merged_archive(&tmp.0.join("image_ev.int")));
    }

    /// 样本：补丁包是类别里同名文件的 update，编号大的先；每个文件只列一次。
    #[test]
    #[ignore = "需要样本游戏（VNAB_CS_SAMPLES）"]
    fn sample_patches_override() {
        for root in crate::samples::games() {
            let table = crate::game::load_vpaths(&root).unwrap();
            let m = Arc::new(Merged::build(&root, &table, &Task::silent()).unwrap());
            let patched: Vec<&File> = m.files.iter().filter(|f| matches!(&f.src, Src::Member(a, _) if patch_number(&a.name()).is_some())).collect();
            println!(
                "{}：{:?}，{} 个文件，补丁里的 {} 个，其中 {} 个是别的文件的 update",
                root.display(),
                m.patches,
                m.files.len(),
                patched.len(),
                patched.iter().filter(|f| !f.over.is_empty()).count()
            );
            for f in &patched {
                println!("   {}:{} ← {} — update 了 {:?}", f.ns, f.name, f.source(), f.over.iter().map(|s| s.place(&root)).collect::<Vec<_>>());
            }
            let mut seen = BTreeSet::new();
            assert!(m.files.iter().all(|f| seen.insert((f.ns.to_lowercase(), normal(&f.name)))));
            for i in m.items("") {
                println!("   [{}] {:?}", i.name, i.count);
            }
            let patches = Patches::open(&root).unwrap();
            for f in patched {
                let (a, i) = patches.find(&f.name).unwrap();
                assert_eq!(f.read().unwrap(), a.read(i).unwrap());
                assert!(m.notes(&f.src.loc()).len() <= 1);
                for o in &f.over {
                    assert_eq!(m.notes(&o.loc()).len(), 1);
                }
            }
        }
    }
}
