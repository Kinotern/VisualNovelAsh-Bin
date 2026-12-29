//! 游戏目录上下文：找封包、按需打开（内存映射）、取文件名密钥，以及把命令行里写的“输入”解析成具体资源。
//!
//! 输入的写法（各命令通用）：
//! - `image:bg01a_111`：虚拟路径（`config\startup.xml` 的类别 + 名字，缺省扩展名可省），散文件目录优先，其次封包；
//! - `image:`：整个类别（散文件目录 + 封包里没有 update、也没有同名散文件的成员）；
//! - `scene.int`：这个封包里所有合适的成员；
//! - `scene.int/HD_06H.cst` 或只写 `HD_06H.cst`：一个成员（只写名字时补丁包里有就是它，否则在所有封包里找，不止一个就报错）；
//! - `D:\x\workplace\archive\out\scene.int\HD_06H.cst`：磁盘上任意一个 .int 里的成员（游戏目录以外的封包也行）；
//! - 磁盘上的文件或目录：散文件（目录里按扩展名挑）。一个写法对得上不止一个东西时报错，要求写全。
//!
//! 成员显示成虚拟路径（封包在 startup.xml 里有类别时）。输出永远写在工作目录里（默认 `<游戏目录>\workplace`）；
//! 工作目录的结构见 [`vnab_core::workplace`]：回封的封包写到 `archive\out\`（存档写到 `save\out\`），游戏目录只读。

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, Result, bail};
use memmap2::Mmap;

use crate::int::{Archive, NameKey};

/// 封包内容：游戏目录里的封包内存映射（只读，不会被本程序改写）；工作目录里的读进内存，
/// 因为它们可能正是这次要覆盖的输出（Windows 上被映射着的文件不能替换）。
enum Backing {
    Map(Mmap),
    Owned(Vec<u8>),
}

/// 打开的封包：内容 + 索引。
pub struct OpenInt {
    pub path: PathBuf,
    data: Backing,
    pub archive: Archive,
    /// 这个封包在 startup.xml 里的类别（游戏目录里的才有）：成员显示成 `类别:名字`。
    pub category: Option<crate::vpath::Category>,
    /// 所属的游戏目录（资源浏览打开的才有）。
    pub owner: Option<PathBuf>,
}

impl OpenInt {
    /// 内存映射打开（游戏目录里的封包）。
    pub fn open(path: &Path, key: Option<NameKey>) -> Result<Self> {
        let file = std::fs::File::open(path).with_context(|| trf!("无法打开 {}", "Cannot open {}", path.display()))?;
        // SAFETY：只读映射；游戏目录只读，运行期间不会被本程序改写。
        let map = unsafe { Mmap::map(&file) }.with_context(|| trf!("映射 {} 失败", "Failed to map {}", path.display()))?;
        Self::with(path, Backing::Map(map), key)
    }

    /// 整份读进内存打开（工作目录里、之后可能被覆盖的封包）。
    pub fn load(path: &Path, key: Option<NameKey>) -> Result<Self> {
        Self::with(path, Backing::Owned(crate::fsx::read(path)?), key)
    }

    fn with(path: &Path, data: Backing, key: Option<NameKey>) -> Result<Self> {
        const INT_CACHE_NS: vnab_core::cache::Scope<'static> = vnab_core::cache::Scope::engine("cs", vnab_core::cache::kind::INDEX);
        const INT_CACHE_MAGIC: &[u8; 8] = b"VNABCSI1";
        let bytes: &[u8] = match &data {
            Backing::Map(m) => m,
            Backing::Owned(v) => v,
        };
        let mut stamp = vnab_core::cache::Stamp::new("index/cs/int", 1);
        stamp.module();
        let stamped = stamp.file(path);
        stamp.bool(key.is_some());
        stamp.u64(u64::from(key.map_or(0, |k| k.0)));
        let cache_key = stamped.then(|| stamp.finish_hex());
        let archive = match cache_key
            .as_deref()
            .and_then(|k| vnab_core::cache::read_bytes(INT_CACHE_NS, k, INT_CACHE_MAGIC))
            .and_then(|b| Archive::from_cache_bytes(&b, bytes.len()))
        {
            Some(a) => a,
            None => {
                let a = Archive::parse(bytes, key).with_context(|| trf!("解析 {} 失败", "Failed to parse {}", path.display()))?;
                if let Some(k) = cache_key.as_deref() {
                    let _ = vnab_core::cache::write_bytes_for(INT_CACHE_NS, k, INT_CACHE_MAGIC, &a.to_cache_bytes(), path);
                }
                a
            }
        };
        Ok(Self { path: path.to_path_buf(), data, archive, category: None, owner: None })
    }

    pub fn bytes(&self) -> &[u8] {
        match &self.data {
            Backing::Map(m) => m,
            Backing::Owned(v) => v,
        }
    }

    pub fn read(&self, index: usize) -> Result<Vec<u8>> {
        let name = &self.archive.entries[index].name;
        self.archive.read(self.bytes(), index).with_context(|| trf!("读取 {name} 失败", "Failed to read {name}"))
    }

    /// 封包文件名（如 `scene.int`）。
    pub fn name(&self) -> String {
        file_name(&self.path)
    }

    /// 按成员名找（不分大小写）。
    pub fn find(&self, name: &str) -> Option<usize> {
        self.archive.entries.iter().position(|e| e.name.eq_ignore_ascii_case(name))
    }
}

pub fn file_name(p: &Path) -> String {
    p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
}

/// 一项改动：资源和它的新内容。
pub type Change = (Target, Vec<u8>);

/// 一个要处理的资源。
#[derive(Clone)]
pub enum Target {
    Member {
        int: Arc<OpenInt>,
        index: usize,
    },
    /// 磁盘上的文件；`rel` 是它在来处里的相对路径（游戏目录、输入的目录；单个文件就是文件名），输出照它放。
    Loose {
        path: PathBuf,
        rel: String,
    },
}

impl Target {
    /// `base` 里的散文件。
    pub fn loose(path: &Path, base: &Path) -> Self {
        Target::Loose { path: path.to_path_buf(), rel: path.strip_prefix(base).map_or_else(|_| file_name(path), |r| r.to_string_lossy().replace('/', "\\")) }
    }

    /// 资源名（成员名或文件名）。
    pub fn name(&self) -> String {
        match self {
            Target::Member { int, index } => int.archive.entries[*index].name.clone(),
            Target::Loose { path, .. } => file_name(path),
        }
    }

    /// 输出时的分组目录：成员是封包名，散文件是 `loose` 加它的相对目录。
    pub fn group(&self) -> String {
        match self {
            Target::Member { int, .. } => int.name(),
            Target::Loose { rel, .. } => loose_group(rel),
        }
    }

    /// 显示用：虚拟路径 `scene:HD_06H`（封包有类别时），否则 `scene.int/HD_06H.cst`；散文件是文件路径。
    pub fn label(&self) -> String {
        match self {
            Target::Member { int, index } => {
                let member = &int.archive.entries[*index].name;
                match &int.category {
                    Some(c) => format!("{}:{}", c.name, c.short(member)),
                    None => format!("{}/{member}", int.name()),
                }
            }
            Target::Loose { path, .. } => path.display().to_string(),
        }
    }

    pub fn read(&self) -> Result<Vec<u8>> {
        match self {
            Target::Member { int, index } => int.read(*index),
            Target::Loose { path, .. } => crate::fsx::read(path),
        }
    }

    /// 同一个东西的键。
    fn key(&self) -> (String, usize) {
        match self {
            Target::Member { int, index } => (int.path.to_string_lossy().to_lowercase(), *index),
            Target::Loose { path, .. } => (path.to_string_lossy().to_lowercase(), usize::MAX),
        }
    }
}

/// 散文件（相对路径 `rel`）的输出分组目录。
pub fn loose_group(rel: &str) -> String {
    match rel.rsplit_once('\\') {
        Some((dir, _)) => format!("loose\\{dir}"),
        None => "loose".to_owned(),
    }
}

/// 同一个东西写了几次只留一个；两个不同的东西会写到同一个输出位置（Windows 不分大小写）时报错。
fn distinct(list: Vec<Target>) -> Result<Vec<Target>> {
    let mut seen = std::collections::HashSet::new();
    let mut places: BTreeMap<String, String> = BTreeMap::new();
    let mut out = Vec::with_capacity(list.len());
    for t in list {
        if !seen.insert(t.key()) {
            continue;
        }
        let place = format!("{}\\{}", t.group(), t.name()).replace('/', "\\").to_lowercase();
        if let Some(other) = places.insert(place, t.label()) {
            bail!(
                "{}",
                trf!("{} 和 {other} 的输出位置相同，请分开处理", "{} and {other} would be written to the same place; process them separately", t.label())
            );
        }
        out.push(t);
    }
    Ok(out)
}

pub fn ext_of(name: &str) -> String {
    name.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase()).unwrap_or_default()
}

pub struct Game {
    pub root: Option<PathBuf>,
    pub work: PathBuf,
    /// 用户指定的文件名密钥（`--name-key`）。
    given_key: Option<NameKey>,
    opened: BTreeMap<String, Arc<OpenInt>>,
    /// 补丁包，第一次用时打开。
    patches: Option<Arc<crate::merged::Patches>>,
    /// startup.xml，第一次用时读。
    vpaths: Option<crate::vpath::Table>,
    /// 已经报过的坏封包（小写名字）。
    broken: std::collections::BTreeSet<String>,
    /// 输出（提醒、进度）和取消。
    pub task: vnab_core::Task,
}

/// 目录里有 KIF 封包（`.int`）和游戏 exe 才算 CatSystem2 游戏目录（工作目录的 `archive\out` 里只有封包，不算）。
/// 认出来的游戏目录随即加上写保护（命令行和图形界面都不会往里写）。读不了的目录报错。
/// 结果按目录缓存：资源浏览器每帧都要问当前位置属于哪个游戏，不能每次都列目录、开文件读头。
pub fn is_game_dir(dir: &Path) -> Result<bool> {
    static SEEN: std::sync::Mutex<BTreeMap<PathBuf, bool>> = std::sync::Mutex::new(BTreeMap::new());
    if let Some(yes) = SEEN.lock().unwrap_or_else(std::sync::PoisonError::into_inner).get(dir) {
        return Ok(*yes);
    }
    let yes = !crate::int::game_exes(dir)?.is_empty() && !archives(dir)?.is_empty();
    if yes {
        crate::fsx::protect(dir);
    }
    SEEN.lock().unwrap_or_else(std::sync::PoisonError::into_inner).insert(dir.to_path_buf(), yes);
    Ok(yes)
}

/// 目录下所有 KIF 封包（按名字排序）。只认文件头是 `KIF\0` 的；目录、文件读不了报错。
pub fn archives(root: &Path) -> Result<Vec<PathBuf>> {
    let mut out = Vec::new();
    for e in std::fs::read_dir(root).with_context(|| trf!("无法读取 {}", "Cannot read {}", root.display()))? {
        let p = e.with_context(|| trf!("无法读取 {}", "Cannot read {}", root.display()))?.path();
        if p.extension().is_some_and(|x| x.eq_ignore_ascii_case("int")) && p.is_file() && is_kif(&p)? {
            out.push(p);
        }
    }
    out.sort();
    Ok(out)
}

/// 文件头是不是 `KIF\0`（不到 8 字节的不是）；读不了报错。
pub fn is_kif(p: &Path) -> Result<bool> {
    let mut head = [0u8; 8];
    let r = std::fs::File::open(p).and_then(|mut f| std::io::Read::read_exact(&mut f, &mut head));
    match r {
        Ok(()) => Ok(crate::int::is_int(&head)),
        Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => Ok(false),
        Err(e) => Err(e).with_context(|| trf!("无法读取 {}", "Cannot read {}", p.display())),
    }
}

/// 读一个文件：没有是 None，其余读不了报错。
pub fn read_if_exists(p: &Path) -> Result<Option<Vec<u8>>> {
    match std::fs::read(p) {
        Ok(b) => Ok(Some(b)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e).with_context(|| trf!("无法读取 {}", "Cannot read {}", p.display())),
    }
}

/// `startup.xml` 的 `<int>` 可直接指向 KIF，也可指向文本 `.lst`；清单行形如
/// `image\\bgimage/image_bg.int`，斜杠前是类别下的虚拟目录，后面是根目录的封包名。
/// 返回的前缀以 `\\` 结尾，直接封包的前缀为空。
pub fn category_archives(root: &Path, category: &crate::vpath::Category) -> Result<Vec<(String, PathBuf)>> {
    let spec = &category.int;
    if spec.is_empty() {
        return Ok(Vec::new());
    }
    if !Path::new(spec).extension().is_some_and(|e| e.eq_ignore_ascii_case("lst")) {
        let p = root.join(spec);
        return Ok(p.is_file().then_some((String::new(), p)).into_iter().collect());
    }
    let list = root.join(spec);
    let bytes = std::fs::read(&list).with_context(|| trf!("无法读取封包清单 {}", "Cannot read archive list {}", list.display()))?;
    let text = std::str::from_utf8(&bytes).with_context(|| trf!("封包清单 {} 不是 UTF-8 文本", "Archive list {} is not UTF-8 text", list.display()))?;
    let mut out = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for (i, line) in text.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let (virtual_dir, archive) = line.split_once('/').with_context(|| trf!("{} 第 {} 行缺少 /", "{} line {} is missing /", list.display(), i + 1))?;
        let virtual_dir = virtual_dir.replace('/', "\\");
        let prefix = if virtual_dir.eq_ignore_ascii_case(&category.name) {
            Some("")
        } else {
            virtual_dir
                .get(..category.name.len())
                .filter(|s| s.eq_ignore_ascii_case(&category.name))
                .and_then(|_| virtual_dir.get(category.name.len()..))
                .and_then(|s| s.strip_prefix('\\'))
        };
        let prefix = prefix.filter(|s| s.is_empty() || s.split('\\').all(|part| !part.is_empty() && part != "." && part != "..")).with_context(|| {
            trf!("{} 第 {} 行的虚拟目录不属于类别 {}", "{} line {} has a virtual directory outside category {}", list.display(), i + 1, category.name)
        })?;
        anyhow::ensure!(
            Path::new(archive).file_name().and_then(|n| n.to_str()) == Some(archive)
                && Path::new(archive).extension().is_some_and(|e| e.eq_ignore_ascii_case("int")),
            "{}",
            trf!("{} 第 {} 行的封包名无效", "{} line {} has an invalid archive name", list.display(), i + 1)
        );
        let p = root.join(archive);
        anyhow::ensure!(
            p.is_file() && is_kif(&p)?,
            "{}",
            trf!("{} 第 {} 行引用的 {} 不是 KIF 封包", "{} line {} refers to {} which is not a KIF archive", list.display(), i + 1, archive)
        );
        anyhow::ensure!(
            seen.insert((prefix.to_ascii_lowercase(), archive.to_ascii_lowercase())),
            "{}",
            trf!("{} 第 {} 行重复", "{} line {} is duplicated", list.display(), i + 1)
        );
        out.push((if prefix.is_empty() { String::new() } else { format!("{prefix}\\") }, p));
    }
    anyhow::ensure!(!out.is_empty(), "{}", trf!("封包清单 {} 没有条目", "Archive list {} has no entries", list.display()));
    Ok(out)
}

impl Game {
    /// `root` 为空时看当前目录是不是游戏目录；工作目录默认 `<游戏>\workplace`。
    pub fn new(root: Option<PathBuf>, work: Option<PathBuf>, task: &vnab_core::Task) -> Result<Self> {
        let root = match root {
            Some(r) => {
                let dir = if r.is_file() { r.parent().map_or_else(PathBuf::new, Path::to_path_buf) } else { r };
                anyhow::ensure!(
                    is_game_dir(&dir)?,
                    "{}",
                    trf!(
                        "{} 不是 CatSystem2 游戏目录（里面要有 exe 和 .int 封包）",
                        "{} is not a CatSystem2 game directory (it must contain an exe and .int archives)",
                        dir.display()
                    )
                );
                Some(dir)
            }
            None => {
                let cwd = std::env::current_dir()?;
                is_game_dir(&cwd)?.then_some(cwd)
            }
        };
        if let Some(r) = &root {
            crate::fsx::protect(r);
        }
        let work = match (work, &root) {
            (Some(w), _) => w,
            (None, Some(r)) => r.join("workplace"),
            (None, None) => std::env::current_dir()?.join("workplace"),
        };
        Ok(Self { root, work, given_key: None, opened: BTreeMap::new(), patches: None, vpaths: None, broken: Default::default(), task: task.clone() })
    }

    pub fn root(&self) -> Result<&Path> {
        self.root.as_deref().context(tr!(
            "这个命令需要游戏目录：用 --game <游戏目录> 指定（目录里要有 .int 封包）",
            "This command needs a game directory: pass --game <game dir> (it must contain .int archives)"
        ))
    }

    /// 工作目录里的一个位置（[`vnab_core::workplace`]）。
    pub fn at(&self, d: vnab_core::workplace::Dir) -> PathBuf {
        d.under(&self.work)
    }

    /// 输出路径相对谁写（`vnab_core::log::path`）：工作目录、游戏目录（没有游戏目录时两个都是工作目录）。
    pub fn bases(&self) -> [PathBuf; 2] {
        [self.work.clone(), self.root.clone().unwrap_or_else(|| self.work.clone())]
    }

    /// `startup.xml`（类别、变量区……）。没有指定游戏目录时是空表；游戏里读不到、写得不对报错（引擎启动时必读它）。
    pub fn vpaths(&mut self) -> Result<&crate::vpath::Table> {
        let t = match self.vpaths.take() {
            Some(t) => t,
            None => match &self.root {
                Some(r) => load_vpaths(r)?,
                None => crate::vpath::Table::default(),
            },
        };
        Ok(self.vpaths.insert(t))
    }

    /// 给游戏目录里的封包记上它的类别（成员按虚拟路径显示用）。
    fn tag(&mut self, int: OpenInt) -> Result<OpenInt> {
        let in_game = self.root.as_deref().is_some_and(|r| int.path.parent() == Some(r));
        let category = if in_game { self.vpaths()?.category_of(&int.name()).cloned() } else { None };
        Ok(OpenInt { category, ..int })
    }

    /// 指定文件名密钥（`--name-key`）。
    pub fn set_key(&mut self, key: NameKey) {
        self.given_key = Some(key);
        if let Some(r) = &self.root {
            crate::int::set_game_key(r, key);
        }
    }

    /// 文件名密钥：用户指定的，其次游戏 exe 里的；没有是 None（打开加密封包时才报错）。
    pub fn key(&self) -> Result<Option<NameKey>> {
        match (self.given_key, &self.root) {
            (Some(k), _) => Ok(Some(k)),
            (None, Some(r)) => crate::int::game_key(r),
            (None, None) => Ok(None),
        }
    }

    pub fn archives(&self) -> Result<Vec<PathBuf>> {
        archives(self.root()?)
    }

    /// 打开封包（游戏目录里的文件名，或任意 .int 的路径；缓存）。
    pub fn open(&mut self, name: &str) -> Result<Arc<OpenInt>> {
        let lower = name.to_lowercase();
        if let Some(o) = self.opened.get(&lower) {
            return Ok(o.clone());
        }
        let given = Path::new(name);
        let path = if given.components().count() > 1 && given.is_file() { given.to_path_buf() } else { self.root()?.join(name) };
        if !path.is_file() {
            bail!("{}", trf!("游戏目录里没有 {name}", "{name} is not in the game directory"));
        }
        let o = self.open_path(&path)?;
        let o = Arc::new(self.tag(o)?);
        self.opened.insert(lower, o.clone());
        Ok(o)
    }

    /// 打开全部封包。打不开的记成失败（命令结尾要调用 `task.summary()`），其余照常。
    pub fn open_all(&mut self) -> Result<Vec<Arc<OpenInt>>> {
        let names: Vec<String> = self.archives()?.iter().map(|p| file_name(p)).collect();
        let mut out = Vec::with_capacity(names.len());
        for n in names {
            out.extend(self.open_or_fail(&n)?);
        }
        Ok(out)
    }

    /// 打开游戏里的一个封包；打不开时记成失败（同一个只记一次）并返回 None。
    pub fn open_or_fail(&mut self, name: &str) -> Result<Option<Arc<OpenInt>>> {
        if self.broken.contains(&name.to_lowercase()) {
            return Ok(None);
        }
        match self.open(name) {
            Ok(o) => Ok(Some(o)),
            Err(e) => {
                self.broken.insert(name.to_lowercase());
                self.task.item_failed(name, &e)?;
                Ok(None)
            }
        }
    }

    /// 补丁包（[`crate::merged`]），第一次用时打开。有打不开的就报错：少了它，看到的就不是引擎用的那一份。
    pub fn patches(&mut self) -> Result<Arc<crate::merged::Patches>> {
        if let Some(p) = &self.patches {
            return Ok(p.clone());
        }
        // 用这个上下文打开的封包：成员显示的名字一致。
        let mut list = Vec::new();
        let archives = self.archives()?;
        let names = match self.root.as_deref() {
            Some(root) => crate::merged::patch_files_for(root, &archives)?,
            None => crate::merged::patch_files(&archives)?,
        };
        for name in names {
            list.push(self.open(&name)?);
        }
        let p = Arc::new(crate::merged::Patches::of(list));
        self.patches = Some(p.clone());
        Ok(p)
    }

    /// 一个资源的种类：看签名，没有签名的 SET、CG 鉴赏表看脚本里写的表格位置。
    pub fn kind_of(&mut self, t: &Target, b: &[u8]) -> Result<crate::kinds::Kind> {
        let signed = crate::kinds::detect(&t.name(), b);
        if signed != crate::kinds::Kind::Other {
            return Ok(signed);
        }
        let int = match t {
            Target::Member { int, .. } => Some(int.name()),
            Target::Loose { rel, .. } => {
                let vp = self.vpaths()?;
                vp.name_of_loose(rel).and_then(|v| vp.find(v.split(':').next()?).map(|c| c.int.clone()))
            }
        };
        let d = match &self.root {
            Some(r) => crate::tables::Detector::of_game(r)?,
            None => Arc::new(crate::tables::Detector::none()),
        };
        Ok(d.kind(int.as_deref(), &t.name(), b))
    }

    /// 封包的这个成员有 update 吗：有的话是那个补丁包的名字（先调用过 [`Game::patches`]）。
    pub fn update_of(&self, int: &OpenInt, index: usize) -> Option<String> {
        let e = int.archive.entries.get(index)?;
        self.patches.as_ref().and_then(|p| p.find(&e.name)).filter(|(a, i)| a.path != int.path || *i != index).map(|(a, _)| a.name())
    }

    fn hidden(&self, int: &OpenInt, index: usize) -> bool {
        self.update_of(int, index).is_some()
    }

    /// 把输入解析成资源，只留扩展名在 `exts` 里的（空 = 全要）；`inputs` 为空时是游戏的全部封包（不按类别名挑，
    /// 由 `exts` 按成员的扩展名筛；打不开的封包记成失败）。
    pub fn targets(&mut self, inputs: &[String], exts: &[&str]) -> Result<Vec<Target>> {
        let wanted = |name: &str| exts.is_empty() || exts.contains(&ext_of(name).as_str());
        let mut out = Vec::new();
        if inputs.is_empty() {
            self.patches()?;
            for int in self.open_all()? {
                // 没点名封包：有 update 的不处理（引擎用的是 update 里的）。
                out.extend(
                    (0..int.archive.entries.len())
                        .filter(|&i| wanted(&int.archive.entries[i].name) && !self.hidden(&int, i))
                        .map(|index| Target::Member { int: int.clone(), index }),
                );
            }
            return distinct(out);
        }
        if self.root.is_some() {
            self.patches()?;
        }
        for input in inputs {
            let got = match self.virtual_input(input, &wanted)? {
                Some(v) => v,
                None => self.plain_input(input, &wanted)?,
            };
            out.extend(got);
        }
        distinct(out)
    }

    /// 虚拟路径的输入：整个类别 `image:`、一个资源 `image:bg01a_111`；不是这种写法、没有这个类别返回 None。
    /// 次序照引擎：补丁包、散文件目录、封包。
    fn virtual_input(&mut self, input: &str, wanted: &dyn Fn(&str) -> bool) -> Result<Option<Vec<Target>>> {
        let Some(root) = self.root.clone() else { return Ok(None) };
        let Some((name, rest)) = input.split_once(':').filter(|(c, _)| c.len() > 1) else { return Ok(None) };
        let vp = self.vpaths()?.clone();
        let Some(cat) = vp.find(name).cloned() else { return Ok(None) };
        let patches = self.patches()?;
        let patched = |m: &str| patches.find(m).map(|(a, i)| Target::Member { int: a.clone(), index: i });
        let dir = root.join(&cat.dir);
        let archive_refs = category_archives(&root, &cat)?;
        let has_int = !archive_refs.is_empty();
        if rest.is_empty() {
            let mut loose: Vec<PathBuf> = if cat.dir.is_empty() || !dir.is_dir() { Vec::new() } else { walk(&dir)? };
            anyhow::ensure!(
                has_int || (!cat.dir.is_empty() && dir.is_dir()),
                "{}",
                trf!(
                    "类别 {name} 的封包 {} 和散文件目录 {} 都不在",
                    "category {name} has neither its archive {} nor its loose folder {}",
                    cat.int,
                    dir.display()
                )
            );
            // 子目录可能是别的类别的（sound 与 sound\a）：只留归这个类别的。
            let prefix = format!("{}:", cat.name);
            loose.retain(|p| {
                wanted(&file_name(p)) && p.strip_prefix(&root).ok().and_then(|r| vp.name_of_loose(&r.to_string_lossy())).is_some_and(|v| v.starts_with(&prefix))
            });
            let mut shadowed: std::collections::HashSet<String> = loose.iter().map(|p| crate::merged::normal(&member_name(&dir, p))).collect();
            let mut out: Vec<Target> = loose.iter().map(|p| patched(&member_name(&dir, p)).unwrap_or_else(|| Target::loose(p, &root))).collect();
            for (prefix, path) in &archive_refs {
                let int = self.open(&file_name(path))?;
                out.extend((0..int.archive.entries.len()).filter_map(|index| {
                    let member = &int.archive.entries[index].name;
                    let virtual_name = format!("{prefix}{member}");
                    (wanted(member) && shadowed.insert(crate::merged::normal(&virtual_name)))
                        .then(|| patched(member).unwrap_or_else(|| Target::Member { int: int.clone(), index }))
                }));
            }
            return Ok(Some(out));
        }
        if cat.int.to_ascii_lowercase().ends_with(".lst") {
            let name = rest.trim_start_matches(['\\', '/']).replace('/', "\\");
            let selected =
                archive_refs.iter().filter(|(prefix, _)| name.get(..prefix.len()).is_some_and(|head| head.eq_ignore_ascii_case(prefix))).collect::<Vec<_>>();
            let (prefix, _) = selected
                .first()
                .with_context(|| trf!("{input}：封包清单 {} 中没有对应的目录", "{input}: archive list {} has no matching directory", cat.int))?;
            let member = name.get(prefix.len()..).unwrap_or_default();
            anyhow::ensure!(!member.is_empty(), "{}", trf!("{input}：缺少成员名", "{input}: missing member name"));
            let member = if member.rsplit(['\\', '/']).next().unwrap_or(member).contains('.') { member.to_owned() } else { format!("{member}.{}", cat.ext) };
            if let Some(t) = patched(&member) {
                return Ok(Some(vec![t]));
            }
            let loose = dir.join(format!("{prefix}{member}"));
            if !cat.dir.is_empty() && loose.is_file() {
                return Ok(Some(vec![Target::loose(&loose, &root)]));
            }
            for (_, path) in selected {
                let int = self.open(&file_name(path))?;
                if let Some(index) = int.find(&member) {
                    return Ok(Some(vec![Target::Member { int, index }]));
                }
            }
            bail!("{}", trf!("封包清单 {} 中没有 {member}（{input}）", "Archive list {} has no member {member} ({input})", cat.int));
        }
        let (int, member) = cat.resolve(rest.trim_start_matches(['\\', '/']));
        anyhow::ensure!(
            !int.is_empty() || !member.contains(['/', '\\']),
            "{}",
            trf!("{input}：名字里带目录的不按类别找，请写 封包/成员", "{input}: names with folders are not looked up by category; write archive/member")
        );
        if let Some(t) = patched(&member) {
            return Ok(Some(vec![t]));
        }
        let loose = dir.join(&member);
        if !cat.dir.is_empty() && loose.is_file() {
            return Ok(Some(vec![Target::loose(&loose, &root)]));
        }
        let arc = self.open(&int)?;
        let index = arc.find(&member).with_context(|| trf!("{int} 里没有 {member}（{input}）", "{int} has no member {member} ({input})"))?;
        Ok(Some(vec![Target::Member { int: arc, index }]))
    }

    /// 别的写法：磁盘上的文件 / 目录、封包、`封包/成员`、成员名。匹配不止一个东西就报错。
    fn plain_input(&mut self, input: &str, wanted: &dyn Fn(&str) -> bool) -> Result<Vec<Target>> {
        let members = |int: &Arc<OpenInt>| -> Vec<Target> {
            (0..int.archive.entries.len()).filter(|&i| wanted(&int.archive.entries[i].name)).map(|index| Target::Member { int: int.clone(), index }).collect()
        };
        let one = |int: Arc<OpenInt>, m: &str| -> Result<Vec<Target>> {
            let index = int.find(m).with_context(|| trf!("{} 里没有 {m}", "{} has no member {m}", int.name()))?;
            Ok(vec![Target::Member { int, index }])
        };
        let path = Path::new(input);
        let bare = path.components().count() == 1;
        let in_root = self.root.as_ref().map(|r| r.join(path)).filter(|p| p.exists());
        // 同一个写法在当前目录和游戏目录里都有、又不是同一个：说不准是哪个。
        if let Some(g) = &in_root
            && path.exists()
            && std::path::absolute(path)? != std::path::absolute(g)?
        {
            bail!(
                "{}",
                trf!(
                    "{input} 在当前目录和游戏目录里都有，请写完整路径",
                    "{input} exists both in the current directory and in the game directory; write the full path"
                )
            );
        }
        let disk = if path.exists() { Some(path.to_path_buf()) } else { in_root };
        if let Some(p) = disk {
            if p.is_dir() {
                let mut files: Vec<PathBuf> = walk(&p)?.into_iter().filter(|f| wanted(&file_name(f))).collect();
                files.sort();
                return Ok(files.iter().map(|f| Target::loose(f, &p)).collect());
            }
            if ext_of(input) == "int" {
                // 游戏目录里的按名字打开（记上类别）；别处的直接打开。
                let in_game = self.root.as_deref().is_some_and(|r| p.parent() == Some(r));
                let int = self.open(&if in_game { file_name(&p) } else { p.display().to_string() })?;
                return Ok(members(&int));
            }
            let base = self.root.clone().filter(|r| p.starts_with(r)).or_else(|| p.parent().map(Path::to_path_buf)).unwrap_or_default();
            return Ok(vec![Target::loose(&p, &base)]);
        }
        // 磁盘上某个 .int 里的一个成员：`D:\x\workplace\archive\out\scene.int\HD_01.cst`（游戏目录以外的封包也行）。
        if let Some((arc, member)) = split_archive_path(input) {
            let int = Arc::new(self.open_path(&arc)?);
            return one(int, &member);
        }
        if let Some((a, m)) = input.split_once(['/', '\\']).filter(|(a, _)| ext_of(a) == "int") {
            let int = self.open(a)?;
            return one(int, m);
        }
        anyhow::ensure!(bare && ext_of(input) != "int", "{}", trf!("没有 {input}", "{input} does not exist"));
        // 只写了成员名：引擎先看补丁包；不在补丁包里的要只在一个封包里有。
        if let Some((a, i)) = self.patches()?.find(input) {
            return Ok(vec![Target::Member { int: a.clone(), index: i }]);
        }
        let mut found = Vec::new();
        for name in self.archives()?.iter().map(|p| file_name(p)).collect::<Vec<_>>() {
            let int = self.open(&name)?;
            if let Some(index) = int.find(input) {
                found.push(Target::Member { int, index });
            }
        }
        match found.len() {
            0 => bail!("{}", trf!("找不到 {input}（既不是文件，也不在任何封包里）", "{input} not found (not a file and not in any archive)")),
            1 => Ok(found),
            _ => {
                let list: Vec<String> = found.iter().map(|t| format!("{}/{}", t.group(), t.name())).collect();
                bail!("{}", trf!("{input} 在几个封包里都有，请写全：{}", "{input} is in several archives; write one of: {}", list.join(tr!("、", ", "))))
            }
        }
    }

    /// 游戏目录里的封包内存映射；别处的（多半是工作目录 archive\out 里回封出来的，之后可能被覆盖）读进内存。
    fn open_path(&self, path: &Path) -> Result<OpenInt> {
        let key = self.key()?;
        let in_game = self.root.as_deref().is_some_and(|r| path.parent() == Some(r));
        if in_game { OpenInt::open(path, key) } else { OpenInt::load(path, key) }
    }

    /// 回封：成员按封包分组重建 → `<工作目录>\archive\out\<封包>`；散文件写到 `archive\out\<相对路径>`，
    /// 存档写到 `save\out\<相对路径>`。返回写出的路径。全部准备好才替换：有一项失败就什么都不写。
    pub fn write_out(&mut self, edits: Vec<Change>) -> Result<Vec<PathBuf>> {
        // 封包的完整路径 → (封包, 成员下标 → 新内容)
        type Pending = (Arc<OpenInt>, BTreeMap<usize, Vec<u8>>);
        let mut by_int: BTreeMap<PathBuf, Pending> = BTreeMap::new();
        let mut loose: Vec<(PathBuf, Vec<u8>)> = Vec::new();
        let mut places: BTreeMap<String, String> = BTreeMap::new();
        let mut place = |out: &Path, from: String| -> Result<()> {
            match places.insert(out.to_string_lossy().to_lowercase(), from.clone()) {
                Some(other) if other != from => {
                    bail!(
                        "{}",
                        trf!(
                            "{other} 和 {from} 都会写到 {}，请分开回封",
                            "{other} and {from} would both be written to {}; repack them separately",
                            out.display()
                        )
                    )
                }
                _ => Ok(()),
            }
        };
        for (t, data) in edits {
            match t {
                Target::Member { int, index } => {
                    place(&self.at(ARCHIVE_OUT).join(int.name()), int.path.display().to_string())?;
                    by_int.entry(int.path.clone()).or_insert_with(|| (int.clone(), BTreeMap::new())).1.insert(index, data);
                }
                Target::Loose { path, rel } => {
                    let dir = if crate::save::is_save(&data) { SAVE_OUT } else { ARCHIVE_OUT };
                    let out = member_path(&self.at(dir), &rel).with_context(|| trf!("{rel} 会写到输出目录外面", "{rel} would escape the output folder"))?;
                    place(&out, path.display().to_string())?;
                    loose.push((out, data));
                }
            }
        }
        let key = self.key()?;
        let mut ready: Vec<(PathBuf, PathBuf, Option<PathBuf>)> = Vec::new();
        let built = (|| -> Result<()> {
            for (int, mut replace) in by_int.into_values() {
                let name = int.name();
                let out = self.at(ARCHIVE_OUT).join(&name);
                // 之前回封过（archive\out 里已有这个封包）就以它为底，前几次的改动不丢；想从原版重来就删掉它。
                let mut remapped = None;
                let base = if out.is_file() && out != int.path {
                    let b = OpenInt::open(&out, key).and_then(|b| {
                        if same_members(&b, &int) {
                            return Ok(b);
                        }
                        let stamped = vnab_kit::incremental::base_archive(&int.path, &out, |_| Ok(true)).is_ok_and(|p| p == out);
                        if stamped {
                            let mut by_name: std::collections::HashMap<String, usize> = std::collections::HashMap::with_capacity(b.archive.entries.len());
                            for (i, e) in b.archive.entries.iter().enumerate() {
                                by_name.entry(e.name.to_ascii_lowercase()).or_insert(i);
                            }
                            let mut map = BTreeMap::new();
                            for (idx, data) in std::mem::take(&mut replace) {
                                let mname = &int.archive.entries[idx].name;
                                let Some(&new_idx) = by_name.get(&mname.to_ascii_lowercase()) else {
                                    anyhow::bail!("{}", tr!("成员和原封包不同", "its members differ from the original archive"));
                                };
                                map.insert(new_idx, data);
                            }
                            remapped = Some(map);
                            return Ok(b);
                        }
                        anyhow::bail!("{}", tr!("成员和原封包不同", "its members differ from the original archive"));
                    });
                    let b = b.with_context(|| {
                        trf!(
                            "{} 里有之前回封的内容，不能接着改；删掉或改名后再回封",
                            "{} holds an earlier repack that cannot be continued; delete or rename it first",
                            out.display()
                        )
                    })?;
                    let [w, r] = self.bases();
                    let shown = vnab_core::log::path(&out, &[&w, &r]);
                    self.task.put(
                        vnab_core::log::Line::info(
                            vnab_core::log::Cat::Pack,
                            trf!("{name} 以已有的 {shown} 为底 — 之前回封的改动都留着", "{name} builds on the existing {shown} — earlier repacks are kept"),
                        )
                        .full_path(&out),
                    );
                    Some(b)
                } else {
                    None
                };
                let effective = remapped.as_ref().unwrap_or(&replace);
                let tmp = write_tmp(base.as_ref().unwrap_or(&int), effective, &out).with_context(|| trf!("回封 {name} 失败", "Failed to rebuild {name}"))?;
                ready.push((tmp, out, (int.path != self.at(ARCHIVE_OUT).join(&name)).then(|| int.path.clone())));
            }
            Ok(())
        })();
        if let Err(e) = built {
            for (tmp, _, _) in &ready {
                let _ = std::fs::remove_file(tmp);
            }
            return Err(e);
        }
        // 先把散文件写进同目录的临时文件，所有临时文件都写好后再统一替换，任一步失败清理全部临时文件。
        let mut staged_loose: Vec<(PathBuf, PathBuf, Option<PathBuf>)> = Vec::new();
        let stage_res = (|| -> Result<()> {
            for (seq, (out, data)) in loose.into_iter().enumerate() {
                let tmp = out.with_file_name(format!(".{}.vnab-part-{seq}", file_name(&out)));
                let r = crate::fsx::write(&tmp, &data);
                if let Err(e) = r {
                    let _ = std::fs::remove_file(&tmp);
                    return Err(e);
                }
                staged_loose.push((tmp, out, None));
            }
            Ok(())
        })();
        if let Err(e) = stage_res {
            for (tmp, _, _) in staged_loose.iter().chain(&ready) {
                let _ = std::fs::remove_file(tmp);
            }
            return Err(e);
        }
        let mut written = Vec::new();
        let all: Vec<(PathBuf, PathBuf, Option<PathBuf>)> = staged_loose.into_iter().chain(ready).collect();
        for (idx, (tmp, out, orig)) in all.iter().enumerate() {
            if let Err(e) = replace_file(tmp, out) {
                for (rem, _, _) in &all[idx..] {
                    let _ = std::fs::remove_file(rem);
                }
                return Err(e);
            }
            if let Some(orig_path) = orig {
                let _ = vnab_kit::incremental::record_base_stamp(orig_path, out);
            }
            written.push(out.clone());
        }
        Ok(written)
    }

    /// 游戏显示名：目录名。
    pub fn title(&self) -> String {
        self.root.as_deref().map(file_name).unwrap_or_default()
    }
}

use vnab_core::workplace::{ARCHIVE_OUT, SAVE_OUT};

/// 两个封包的成员表相同（个数、名字一致），成员下标可以通用。
fn same_members(a: &OpenInt, b: &OpenInt) -> bool {
    a.archive.entries.len() == b.archive.entries.len() && a.archive.entries.iter().zip(&b.archive.entries).all(|(x, y)| x.name.eq_ignore_ascii_case(&y.name))
}

/// 重建封包：边重建边写进 `out` 旁边的临时文件（image.int 这种上 GB 的封包不整份留在内存），返回临时文件。
/// 调用方确认无误、放开对 `out` 的映射后用 [`replace_file`] 换上；中途出错时原来的 `out` 不受影响。
pub fn write_tmp(src: &OpenInt, replace: &BTreeMap<usize, Vec<u8>>, out: &Path) -> Result<PathBuf> {
    let tmp = out.with_extension("int.tmp");
    let r = (|| -> Result<()> {
        let mut file = std::io::BufWriter::with_capacity(1 << 20, crate::fsx::create(&tmp)?);
        src.archive.rebuild_to(src.bytes(), replace, &mut file)?;
        let file = file.into_inner().map_err(|e| e.into_error())?;
        file.sync_all()?;
        Ok(())
    })();
    if let Err(e) = r {
        let _ = std::fs::remove_file(&tmp);
        return Err(e.context(trf!("无法写入 {}", "cannot write {}", tmp.display())));
    }
    Ok(tmp)
}

/// 用写好的临时文件替换 `out`。
pub fn replace_file(tmp: &Path, out: &Path) -> Result<()> {
    std::fs::rename(tmp, out)
        .with_context(|| trf!("无法用 {} 替换 {}（文件被占用？）", "cannot replace {1} with {0} (file in use?)", tmp.display(), out.display()))
}

/// 成员名 → 解包目录下的路径（名字里的 `\` / `/` 当子目录）。名字里有 `..`、盘符、空段这类会跑出 `dir` 的写法时返回 None。
pub fn member_path(dir: &Path, name: &str) -> Option<PathBuf> {
    let mut p = dir.to_path_buf();
    for part in name.split(['\\', '/']) {
        if part.is_empty() || part == "." || part == ".." || part.contains(':') {
            return None;
        }
        p.push(part);
    }
    Some(p)
}

/// 解包目录下的文件 → 成员名（子目录用 `\` 连接，和封包里的写法一致）。
pub fn member_name(dir: &Path, path: &Path) -> String {
    let rel = path.strip_prefix(dir).unwrap_or(path);
    rel.components().map(|c| c.as_os_str().to_string_lossy().into_owned()).collect::<Vec<_>>().join("\\")
}

/// 递归列出目录下的文件（按路径排序）；读不了的目录报错。
pub fn walk(dir: &Path) -> Result<Vec<PathBuf>> {
    let mut out = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        let bad = || trf!("无法读取 {}", "Cannot read {}", d.display());
        for e in std::fs::read_dir(&d).with_context(bad)? {
            let p = e.with_context(bad)?.path();
            if p.is_dir() {
                stack.push(p);
            } else {
                out.push(p);
            }
        }
    }
    out.sort();
    Ok(out)
}

/// 游戏的 `startup.xml`：散文件 `config\startup.xml` 优先（引擎也是散文件优先），没有才是 `config.int` 里的那份；都没有报错。
pub fn startup_xml(root: &Path) -> Result<Vec<u8>> {
    if let Some(b) = read_if_exists(&root.join("config").join("startup.xml"))? {
        return Ok(b);
    }
    let int = root.join("config.int");
    let missing = || trf!("{} 里没有 config\\startup.xml（引擎启动时必读）", "{} has no config\\startup.xml (the engine requires it)", root.display());
    anyhow::ensure!(int.is_file(), "{}", missing());
    let arc = OpenInt::open(&int, crate::int::game_key(root)?)?;
    arc.read(arc.find("startup.xml").with_context(missing)?)
}

/// 游戏的 `startup.xml`，解析好的。
pub fn load_vpaths(root: &Path) -> Result<crate::vpath::Table> {
    crate::vpath::Table::parse(&startup_xml(root)?).with_context(|| trf!("{} 的 startup.xml", "startup.xml of {}", root.display()))
}

static CATALOG_CACHE: std::sync::Mutex<BTreeMap<(PathBuf, bool), Arc<crate::resnotes::Catalog>>> = std::sync::Mutex::new(BTreeMap::new());

/// 游戏的资源目录（剧本反汇编里的 `; @resource` 注释用）：引擎能找到的文件（[`crate::merged`]）。按游戏目录缓存。
pub fn resource_catalog(root: &Path) -> Result<Arc<crate::resnotes::Catalog>> {
    let cache_key = (root.to_path_buf(), crate::i18n::zh());
    if let Some(c) = CATALOG_CACHE.lock().unwrap_or_else(std::sync::PoisonError::into_inner).get(&cache_key) {
        return Ok(c.clone());
    }
    let table = load_vpaths(root)?;
    let merged = crate::merged::Merged::build(root, &table, &vnab_core::Task::silent())?;
    Ok(resource_catalog_with_merged(root, &merged))
}

/// 复用已建好的 [`crate::merged::Merged`] 获取或构建资源目录（与 [`resource_catalog`] 共享缓存）。
pub fn resource_catalog_with_merged(root: &Path, merged: &crate::merged::Merged) -> Arc<crate::resnotes::Catalog> {
    let cache_key = (root.to_path_buf(), crate::i18n::zh());
    if let Some(c) = CATALOG_CACHE.lock().unwrap_or_else(std::sync::PoisonError::into_inner).get(&cache_key) {
        return c.clone();
    }
    let c = Arc::new(crate::resnotes::Catalog::new(merged.files.iter().map(|f| (format!("{}:{}", f.ns, f.name), f.place(root)))));
    CATALOG_CACHE.lock().unwrap_or_else(std::sync::PoisonError::into_inner).insert(cache_key, c.clone());
    c
}

/// 游戏文字的编码（读取编码 `auto` 时，几种编码都解得开的文件拿它核对，见 [`crate::text::Read`]）。靠试：
/// 剧本（合并补丁后引擎能找到的全部 .cst）里的说话人名逐个试 [`crate::text::CANDIDATES`]，几种都解得开时用 startup.xml
/// `<VOICE>` 各通道的 `<voice>`（谁的声音；按 XML 自己声明的编码读，和剧本的编码无关）核对：某个说话人名（不全是 ASCII）
/// 是某个 `<voice>` 的一部分，这种编码才算匹配。唯一才认；不匹配、或几种都匹配时报错，让用户指定。按游戏目录缓存。
pub fn text_codepage(root: &Path) -> Result<crate::text::Codepage> {
    type Stamp = Vec<(PathBuf, u64, Option<std::time::SystemTime>)>;
    static CACHE: std::sync::Mutex<BTreeMap<PathBuf, (Stamp, crate::text::Codepage)>> = std::sync::Mutex::new(BTreeMap::new());
    let mut stamp: Stamp = Vec::new();
    for p in archives(root)? {
        let m = std::fs::metadata(&p).with_context(|| p.display().to_string())?;
        stamp.push((p, m.len(), m.modified().ok()));
    }
    let startup = root.join("config").join("startup.xml");
    if let Ok(m) = std::fs::metadata(&startup) {
        stamp.push((startup, m.len(), m.modified().ok()));
    }
    if let Some((s, cp)) = CACHE.lock().unwrap_or_else(std::sync::PoisonError::into_inner).get(root)
        && *s == stamp
    {
        return Ok(*cp);
    }
    let table = load_vpaths(root)?;
    let key = crate::int::game_key(root)?;
    let patches = crate::merged::Patches::open(root)?;
    let mut names: std::collections::BTreeSet<Vec<u8>> = std::collections::BTreeSet::new();
    let mut collect_scene = |label: &str, data: &[u8]| -> Result<()> {
        // 按 cp932 无损读再编回：就是原字节。
        let scene = crate::cst::Scene::parse_with(data, crate::text::ENGINE).with_context(|| label.to_owned())?;
        for r in &scene.records {
            if let crate::cst::Record::Name(n) = r {
                names.insert(crate::text::encode(n, crate::text::ENGINE)?);
            }
        }
        Ok(())
    };
    // 只扫含 .cst 的封包 / 目录和补丁包，跳过 image.int / pcm_*.int / movie.int 等大包。
    let mut seen_cst: std::collections::HashSet<String> = std::collections::HashSet::new();
    let scan_category = |c: &crate::vpath::Category,
                         only_cst_cat: bool,
                         seen_cst: &mut std::collections::HashSet<String>,
                         collect_scene: &mut dyn FnMut(&str, &[u8]) -> Result<()>|
     -> Result<()> {
        let is_cst_cat = c.ext.eq_ignore_ascii_case("cst") || c.name.eq_ignore_ascii_case("scene");
        if only_cst_cat && !is_cst_cat {
            return Ok(());
        }
        if !only_cst_cat && is_cst_cat {
            return Ok(());
        }
        let dir = root.join(&c.dir);
        if is_cst_cat && !c.dir.is_empty() && dir.is_dir() {
            let prefix = format!("{}:", c.name);
            for p in walk(&dir)? {
                if ext_of(&file_name(&p)) != "cst" {
                    continue;
                }
                let mine = p.strip_prefix(root).ok().and_then(|r| table.name_of_loose(&r.to_string_lossy())).is_some_and(|v| v.starts_with(&prefix));
                if !mine {
                    continue;
                }
                let mem = member_name(&dir, &p);
                let norm = crate::merged::normal(&mem);
                if !seen_cst.insert(norm) {
                    continue;
                }
                if let Some((pa, pi)) = patches.find(&mem) {
                    collect_scene(&format!("{}:{mem}", pa.name()), &pa.read(pi)?)?;
                } else {
                    collect_scene(&p.display().to_string(), &crate::fsx::read(&p)?)?;
                }
            }
        }
        for (_, int) in category_archives(root, c)? {
            let a = OpenInt::open(&int, key)?;
            for (i, e) in a.archive.entries.iter().enumerate() {
                if ext_of(&e.name) != "cst" {
                    continue;
                }
                let norm = crate::merged::normal(&e.name);
                if !seen_cst.insert(norm) {
                    continue;
                }
                if let Some((pa, pi)) = patches.find(&e.name) {
                    collect_scene(&format!("{}:{}", pa.name(), e.name), &pa.read(pi)?)?;
                } else {
                    collect_scene(&format!("{}:{}", a.name(), e.name), &a.read(i)?)?;
                }
            }
        }
        Ok(())
    };
    let used: Vec<_> = table.used(|p| !p.is_empty() && root.join(p).exists()).collect();
    for c in &used {
        scan_category(c, true, &mut seen_cst, &mut collect_scene)?;
    }
    for (pa, pi) in patches.winners() {
        let Some(e) = pa.archive.entries.get(pi) else { continue };
        if ext_of(&e.name) == "cst" && seen_cst.insert(crate::merged::normal(&e.name)) {
            collect_scene(&format!("{}:{}", pa.name(), e.name), &pa.read(pi)?)?;
        }
    }
    if seen_cst.is_empty() {
        for c in &used {
            scan_category(c, false, &mut seen_cst, &mut collect_scene)?;
        }
    }
    let voices: Vec<&str> = table.categories.iter().filter_map(|c| c.voice.as_deref()).filter(|v| !v.is_ascii()).collect();
    let samples: Vec<&[u8]> = names.iter().map(Vec::as_slice).collect();
    let cp = scene_codepage(&samples, &voices).with_context(|| {
        trf!(
            "游戏文字的编码：剧本里的说话人名（{} 个）按各编码解出来，和 startup.xml 的 <voice>（{} 个）不匹配，用 --encoding 指定",
            "the game's text encoding: the speaker names in the scenes ({} of them) match none of the startup.xml <voice> entries ({}) under any encoding; pass --encoding",
            names.len(),
            voices.len()
        )
    })?;
    CACHE.lock().unwrap_or_else(std::sync::PoisonError::into_inner).insert(root.to_path_buf(), (stamp, cp));
    Ok(cp)
}

/// Translated speaker names need not equal the original VOICE display names.
/// Use a unique strict decoder first; use VOICE only to arbitrate ambiguity.
fn scene_codepage(samples: &[&[u8]], voices: &[&str]) -> Result<crate::text::Codepage> {
    let candidates = crate::text::CANDIDATES.iter().copied().filter(|cp| samples.iter().all(|s| vnab_core::encoding::clean(s, *cp))).collect::<Vec<_>>();
    if let [only] = candidates.as_slice() {
        return Ok(*only);
    }
    vnab_core::encoding::probe(samples, &crate::text::CANDIDATES, |cp| {
        samples.iter().map(|n| crate::text::decode(n, cp)).any(|n| {
            let n = n.trim();
            !n.is_ascii() && voices.iter().any(|v| v.contains(n))
        })
    })
}

/// 按虚拟路径读一个资源（`config:cglist.dat`）：补丁包、散文件目录、封包；没有这个类别、没有这个文件是 None，读不了报错。
#[cfg(test)]
pub fn read_virtual(root: &Path, table: &crate::vpath::Table, spec: &str) -> Result<Option<Vec<u8>>> {
    let Some((cat, name)) = spec.split_once(':') else { return Ok(None) };
    let Some(cat) = table.find(cat) else { return Ok(None) };
    let (int, member) = cat.resolve(name);
    if let Some((a, i)) = crate::merged::Patches::open(root)?.find(&member) {
        return a.read(i).map(Some);
    }
    if !cat.dir.is_empty()
        && let Some(b) = read_if_exists(&root.join(&cat.dir).join(&member))?
    {
        return Ok(Some(b));
    }
    let path = root.join(&int);
    if int.is_empty() || !path.is_file() {
        return Ok(None);
    }
    let arc = OpenInt::open(&path, crate::int::game_key(root)?)?;
    arc.find(&member).map(|i| arc.read(i)).transpose()
}

/// 存档目录：`startup.xml` 的 `<FOLDER><save>`，照引擎展开（原版 cs2.exe `0x5D8D60`）：`%USERPROFILE%` 是用户应用数据目录
/// （%APPDATA%），`%ProgramData%` / `%ALLUSERSPROFILE%` 是公用的应用数据目录，`%title%` 是 `<APP><title>`，
/// `%brand%` 是 `<APP><brand>`（没写时用编进 exe 的值，这里读不出，报错）。相对路径以游戏目录为起点。目录要在。
pub fn save_dir(root: &Path) -> Result<PathBuf> {
    let dir = expand_save_dir(&load_vpaths(root)?, root)?;
    anyhow::ensure!(
        dir.is_dir(),
        "{}",
        trf!("存档目录 {} 不在（游戏还没运行过？）", "the save folder {} does not exist (has the game been run yet?)", dir.display())
    );
    Ok(dir)
}

fn expand_save_dir(table: &crate::vpath::Table, root: &Path) -> Result<PathBuf> {
    let pattern = table.save.as_deref().context(tr!("startup.xml 没有 <FOLDER><save>", "startup.xml has no <FOLDER><save>"))?;
    let env = |name: &str| std::env::var(name).with_context(|| trf!("没有环境变量 {name}", "environment variable {name} is not set"));
    let mut path = String::new();
    for (i, part) in pattern.split('%').enumerate() {
        if i % 2 == 0 {
            path.push_str(part);
            continue;
        }
        path.push_str(&match part {
            "USERPROFILE" => env("APPDATA")?,
            "ProgramData" | "ALLUSERSPROFILE" => env("ProgramData")?,
            "title" => table.title.clone().context(tr!("startup.xml 没有 <APP><title>", "startup.xml has no <APP><title>"))?,
            "brand" => table.brand.clone().context(tr!(
                "存档目录里的 %brand% 是编进 exe 的（startup.xml 没有 <APP><brand>），无法读取：在命令里直接写存档文件或存档目录",
                "%brand% in the save folder is compiled into the exe (startup.xml has no <APP><brand>) and cannot be read: pass the save files or the save folder on the command line"
            ))?,
            // 引擎不认的原样留着。
            other => format!("%{other}%"),
        });
    }
    let p = PathBuf::from(&path);
    Ok(if p.is_relative() { root.join(p) } else { p })
}

/// `…\某个.int\成员` → (磁盘上的封包, 成员名)：从左往右找第一个是文件的 `.int` 前缀（只写封包名的不算，那是游戏里的封包）。
fn split_archive_path(input: &str) -> Option<(PathBuf, String)> {
    let lower = input.to_ascii_lowercase();
    let mut from = 0;
    while let Some(at) = lower[from..].find(".int") {
        let end = from + at + 4;
        let rest = &input[end..];
        if let Some(member) = rest.strip_prefix(['/', '\\']).filter(|m| !m.is_empty())
            && input[..end].contains(['/', '\\', ':'])
            && Path::new(&input[..end]).is_file()
        {
            return Some((PathBuf::from(&input[..end]), member.to_owned()));
        }
        from = end;
    }
    None
}

/// 游戏目录的引擎分析里的一行：标签、值、依据（计算方法，简短的说明）、值缩短了时的全文。
pub struct Fact {
    pub label: String,
    pub value: String,
    pub note: String,
    pub full: String,
}

impl Fact {
    /// 浏览器控制台里的一行（类别列放类别词，正文是“标签 值 — 依据：…”）。
    pub fn line(&self) -> String {
        let mut t = trf!("{}：{}", "{}: {}", self.label, self.value);
        if !self.note.is_empty() {
            t = format!("{t} {}", vnab_core::log::note_text(&self.note));
        }
        t
    }
}

/// 游戏目录的引擎分析（资源浏览器进游戏目录时显示在控制台，`info` 也列出）：
/// 判断单个封包成员的内部压缩算法名称（供 `pak list` 压缩列展示）。
///
/// CatSystem2 的 `KIF` 封包容器本身不做压缩；内部使用 zlib 压缩的格式包括
/// `.cst`（CatScene）、`.fes`（FES）、`.qdb`（KCDB）、`.hg3` / `.hg2`（HG 图像）。
#[must_use]
pub fn member_compression_label(name: &str) -> &'static str {
    if matches!(ext_of(name).as_str(), "cst" | "fes" | "qdb" | "hg3" | "hg2") { "zlib" } else { tr!("无", "None") }
}

/// 概括封包内成员的压缩算法（供概览与 `info` 封包表压缩列展示）。
#[must_use]
pub fn archive_compression_summary(archive: &crate::int::Archive) -> &'static str {
    if archive.entries.iter().any(|e| matches!(ext_of(&e.name).as_str(), "cst" | "fes" | "qdb" | "hg3" | "hg2")) { "zlib" } else { tr!("无", "None") }
}

/// 精简汇总游戏 exe 的宿主函数表规模（多 exe 规模一致时自动去重合并）。
#[must_use]
pub fn host_tables_summary(root: &Path) -> Option<String> {
    let list = crate::kcs::natives::game_tables(root).ok()?;
    let format_tables = |tables: &[crate::kcs::natives::ExeTable]| -> String {
        let mut ord: Vec<String> = Vec::new();
        let mut par: Vec<String> = Vec::new();
        let mut mot: Vec<String> = Vec::new();
        for t in tables {
            let item = match t.variant {
                Some(v) => format!("{} ({v})", vnab_core::log::count(t.entries.len())),
                None => vnab_core::log::count(t.entries.len()),
            };
            match t.table {
                crate::kcs::natives::Table::Ordinary => ord.push(item),
                crate::kcs::natives::Table::Particle => par.push(item),
                crate::kcs::natives::Table::Motion => mot.push(item),
            }
        }
        let mut parts = Vec::new();
        if !ord.is_empty() {
            parts.push(trf!("普通 {}", "Ordinary {}", ord.join(" / ")));
        }
        if !par.is_empty() {
            parts.push(trf!("粒子 {}", "Particle {}", par.join(" / ")));
        }
        if !mot.is_empty() {
            parts.push(trf!("动作 {}", "Motion {}", mot.join(" / ")));
        }
        parts.join(" · ")
    };
    let mut rendered: Vec<(String, String)> = Vec::new();
    for (p, res) in list {
        if let Ok(tables) = res {
            let s = format_tables(&tables);
            if !s.is_empty() {
                rendered.push((file_name(&p), s));
            }
        }
    }
    let first = rendered.first()?.1.clone();
    if rendered.iter().all(|(_, s)| *s == first) {
        Some(first)
    } else {
        Some(rendered.into_iter().map(|(exe, s)| format!("{exe}: {s}")).collect::<Vec<_>>().join("；"))
    }
}

/// exe 的 `KEY_CODE` / `V_CODE2` 资源与推导出的 Blowfish 密钥、口令、文件名密钥；exe 里的宿主函数表；各封包的种子与数据密钥。
/// 只供显示：哪一项算不出来就把原因写在那一项里。
pub fn analyze(root: &Path, archives_too: bool) -> Vec<Fact> {
    analyze_with(root, archives_too, |p, k| OpenInt::open(p, k).map(Arc::new))
}

/// 同 [`analyze`]，允许调用方提供已缓存的封包打开函数（避免重复 mmap / 解析封包索引）。
pub fn analyze_with(root: &Path, archives_too: bool, open: impl Fn(&Path, Option<NameKey>) -> Result<Arc<OpenInt>>) -> Vec<Fact> {
    let mut out: Vec<Fact> = Vec::new();
    let mut put = |label: &str, value: String, note: &str| out.push(Fact { label: label.to_owned(), value, note: note.to_owned(), full: String::new() });
    match crate::int::game_keys(root) {
        Ok(list) if list.is_empty() => put(
            tr!("文件名密钥", "Name key"),
            tr!("exe 里没有 V_CODE2 资源", "no V_CODE2 resource in the exe").to_owned(),
            tr!("加密的封包按内容签名反推", "recovered from the archive contents for encrypted archives"),
        ),
        Ok(list) => {
            for (p, k) in &list {
                put("exe", file_name(p), tr!("有 V_CODE2 资源", "has a V_CODE2 resource"));
                put(
                    "KEY_CODE",
                    k.key_code.as_ref().map_or_else(|| tr!("没有", "none").to_owned(), |c| crate::io::hex(c)),
                    tr!("PE 资源原样", "PE resource as is"),
                );
                put(
                    tr!("Blowfish 密钥", "Blowfish key"),
                    trf!("{}，即 \"{}\"", "{}, i.e. \"{}\"", crate::io::hex(&k.blowfish), String::from_utf8_lossy(&k.blowfish)),
                    tr!("KEY_CODE[i] ^ 0xCD；没有 KEY_CODE 时 = \"windmill\"", "KEY_CODE[i] ^ 0xCD; \"windmill\" without KEY_CODE"),
                );
                put("V_CODE2", crate::io::hex(&k.v_code2), tr!("PE 资源原样，是密文", "PE resource as is, ciphertext"));
                put(
                    tr!("口令", "Passphrase"),
                    format!("\"{}\"", crate::text::decode(&k.passphrase, crate::text::ENGINE)),
                    tr!("Blowfish-LE(密钥) 按 8 字节块解 V_CODE2，取到第一个 0", "Blowfish-LE(key) decrypts V_CODE2 in 8-byte blocks, up to the first 0"),
                );
                put(
                    tr!("文件名密钥", "Name key"),
                    format!("0x{:08X}", k.name_key.0),
                    tr!(
                        "k=FFFFFFFF；每字节 b：k^=b<<24，8 次 k=(k<<1)^(k>>31)·04C11DB7，k=~k",
                        "k=FFFFFFFF; per byte b: k^=b<<24, 8× k=(k<<1)^(k>>31)·04C11DB7, k=~k"
                    ),
                );
            }
        }
        Err(e) => put(tr!("文件名密钥", "Name key"), format!("{e:#}"), ""),
    }
    let key = match crate::int::game_key_source(root) {
        Ok(Some((k, source))) => {
            let from = match source {
                crate::int::KeySource::Given => tr!("--name-key 指定", "given by --name-key").to_owned(),
                crate::int::KeySource::Exe(p) => trf!("{} 的 V_CODE2", "V_CODE2 of {}", file_name(&p)),
                crate::int::KeySource::Found => tr!(
                    "按封包内容签名在 2³² 里反推，全部封包核对过、唯一",
                    "recovered over 2³² from the archive content signatures, checked against every archive, unique"
                )
                .to_owned(),
            };
            put(tr!("用的文件名密钥", "Name key in use"), format!("0x{:08X}", k.0), &from);
            Some(k)
        }
        Ok(None) => None,
        Err(e) => {
            put(tr!("文件名密钥", "Name key"), format!("{e:#}"), "");
            None
        }
    };
    let short = |t: crate::kcs::natives::Table| match t {
        crate::kcs::natives::Table::Ordinary => tr!("普通", "ordinary"),
        crate::kcs::natives::Table::Motion => tr!("动作", "motion"),
        crate::kcs::natives::Table::Particle => tr!("粒子", "particle"),
    };
    // 宿主函数表：每个引擎 exe 的。
    match crate::kcs::natives::game_tables(root) {
        Ok(list) if list.is_empty() => put(tr!("宿主函数表", "Host tables"), tr!("没有引擎 exe", "no engine executable").to_owned(), ""),
        Ok(list) => {
            for (p, tables) in list {
                let tables = match tables {
                    Ok(t) => t,
                    Err(e) => {
                        put(tr!("宿主函数表", "Host tables"), trf!("{}：{e:#}", "{}: {e:#}", file_name(&p)), "");
                        continue;
                    }
                };
                for t in &tables {
                    let variant = t.variant.map(|v| format!(" {v}")).unwrap_or_default();
                    put(
                        &trf!("宿主函数表 {}{variant}", "Host table {}{variant}", short(t.table)),
                        trf!("0x{:08X}，{}，{}", "0x{:08X}, {}, {}", t.address, crate::many(t.entries.len(), "项", "entries"), file_name(&p)),
                        tr!("exe 写进 VM+0x38 给虚拟机用的表，到第一个空指针为止", "the table the exe stores at VM+0x38, up to the first null pointer"),
                    );
                }
            }
        }
        Err(e) => put(tr!("宿主函数表", "Host tables"), format!("{e:#}"), ""),
    }
    // 各封包：种子与数据密钥（`info` 写在“读取”组的表里，不要这几行）。
    let mut first = true;
    let list = match archives(root) {
        _ if !archives_too => Vec::new(),
        Ok(l) => l,
        Err(e) => {
            put(tr!("封包", "Archives"), format!("{e:#}"), "");
            Vec::new()
        }
    };
    for p in list {
        let int = match open(&p, key) {
            Ok(i) => i,
            Err(e) => {
                put(&file_name(&p), format!("{e:#}"), "");
                continue;
            }
        };
        let a = &int.archive;
        let note = if std::mem::take(&mut first) {
            tr!(
                "seed = 第 0 行长度字段；数据密钥 = MT19937(seed，69069 初始化) 第一个输出字，Blowfish-LE 4 字节；名字按 MT(名字密钥+行号) 在 52 个字母上轮换",
                "seed = length field of row 0; data key = first output of MT19937(seed, 69069 init), 4-byte Blowfish-LE; names rotate over 52 letters by MT(name key + row)"
            )
        } else {
            ""
        };
        put(
            &file_name(&p),
            match a.seed {
                Some(seed) => trf!(
                    "seed 0x{seed:08X} → 数据密钥 0x{:08X}，{}",
                    "seed 0x{seed:08X} → data key 0x{:08X}, {}",
                    crate::int::data_key(seed),
                    vnab_core::log::items(a.entries.len(), "个成员", "members")
                ),
                None => trf!("明文，{}", "plain, {}", vnab_core::log::items(a.entries.len(), "个成员", "members")),
            },
            note,
        );
    }
    // 长的十六进制（KEY_CODE、V_CODE2）写成头 8 尾 5，全文放进 full。
    for f in &mut out {
        if f.value.len() > 16 && f.value.bytes().all(|b| b.is_ascii_hexdigit()) {
            f.full = std::mem::take(&mut f.value);
            f.value = vnab_core::log::hash(&f.full);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use vnab_core::Task;

    #[test]
    fn translated_speakers_use_the_unique_strict_encoding() {
        use crate::text::{Codepage, encode_plain};
        let raw = encode_plain("鬼", Codepage::Gbk).unwrap();
        // This translated name has a byte pair invalid in CP932.
        let names = [raw.as_slice(), &[0xa1, 0xa3][..]];
        assert_eq!(scene_codepage(&names, &["こはる", "紗雪"]).unwrap(), Codepage::Gbk);
        assert!(scene_codepage(&[&[0x82, 0xa0]], &["translated name"]).is_err());
        assert_eq!(scene_codepage(&[&[0x82, 0xa0]], &["あ"]).unwrap(), Codepage::Cp932);
    }

    #[test]
    fn split_volumes_share_the_category_root() {
        let tmp = crate::samples::temp_dir("root-volumes");
        let root = &tmp.0;
        std::fs::create_dir(root.join("config")).unwrap();
        std::fs::write(root.join("game.exe"), b"not a PE").unwrap();
        std::fs::write(root.join("config/startup.xml"), b"<INT><int00><name>image</name><int>image.lst</int><ext>hg3</ext><dir>image</dir></int00></INT>")
            .unwrap();
        std::fs::write(root.join("image.lst"), b"image/image00.int\r\nIMAGE/image01.int\r\n").unwrap();
        std::fs::write(root.join("image00.int"), kif(&[("a.hg3", b"first")])).unwrap();
        std::fs::write(root.join("image01.int"), kif(&[("a.hg3", b"shadowed"), ("b.hg3", b"second")])).unwrap();
        let table = load_vpaths(root).unwrap();
        let refs = category_archives(root, table.find("image").unwrap()).unwrap();
        assert_eq!(refs.iter().map(|r| r.0.as_str()).collect::<Vec<_>>(), ["", ""]);
        let mut game = Game::new(Some(root.clone()), None, &Task::silent()).unwrap();
        let targets = game.targets(&["image:b".to_owned()], &["hg3"]).unwrap();
        assert_eq!(targets.len(), 1);
        assert_eq!(targets[0].read().unwrap(), b"second");
        let all = game.targets(&["image:".to_owned()], &["hg3"]).unwrap();
        assert_eq!(all.len(), 2);
        assert_eq!(game.targets(&["image:a".to_owned()], &["hg3"]).unwrap()[0].read().unwrap(), b"first");
        let merged = crate::merged::Merged::build(root, &table, &Task::silent()).unwrap();
        assert!(merged.files.iter().any(|f| f.id() == "image/a"));
        assert!(merged.files.iter().any(|f| f.id() == "image/b"));
    }
    use crate::int::Layout;

    fn kif(members: &[(&str, &[u8])]) -> Vec<u8> {
        let m: Vec<(String, Vec<u8>)> = members.iter().map(|(n, d)| ((*n).to_owned(), d.to_vec())).collect();
        Archive::build(&m, Layout::Plain, None).unwrap()
    }

    /// 一个明文封包的小游戏：config\\startup.xml、image.int、kcs.int、补丁包。
    fn game(name: &str) -> (crate::samples::TempDir, Game) {
        let tmp = crate::samples::temp_dir(name);
        let root = tmp.0.join("game");
        std::fs::create_dir_all(root.join("config")).unwrap();
        std::fs::create_dir_all(root.join("image")).unwrap();
        std::fs::write(root.join("a.exe"), b"not a real exe").unwrap();
        std::fs::write(
            root.join("config").join("startup.xml"),
            "<document><INT><int00><name>image</name><int>image.int</int><ext>hg3</ext><dir>image</dir></int00>\
             <int01><name>kcs</name><int>kcs.int</int><ext>kcs</ext><dir>kcs</dir></int01></INT>\
             <FOLDER><save>%ProgramData%\\x\\%title%</save></FOLDER><APP><title>T</title></APP></document>",
        )
        .unwrap();
        std::fs::write(root.join("image.int"), kif(&[("a.hg3", b"1"), ("b.hg3", b"2"), ("p.hg3", b"3")])).unwrap();
        std::fs::write(root.join("kcs.int"), kif(&[("a.hg3", b"9"), ("m.kcs", b"k")])).unwrap();
        std::fs::write(root.join("update01.int"), kif(&[("p.hg3", b"new")])).unwrap();
        std::fs::write(root.join("image").join("b.hg3"), b"loose").unwrap();
        let g = Game::new(Some(root), Some(tmp.0.join("work")), &vnab_core::Task::silent()).unwrap();
        (tmp, g)
    }

    fn one(g: &mut Game, input: &str) -> Result<Vec<u8>> {
        let t = g.targets(&[input.to_owned()], &[])?;
        anyhow::ensure!(t.len() == 1, "{}", t.len());
        t[0].read()
    }

    #[test]
    fn inputs_follow_the_engine_and_reject_ambiguity() {
        let (_tmp, mut g) = game("inputs");
        assert_eq!(one(&mut g, "image:a").unwrap(), b"1");
        assert_eq!(one(&mut g, "image:b").unwrap(), b"loose");
        assert_eq!(one(&mut g, "image:p").unwrap(), b"new");
        assert_eq!(one(&mut g, "p.hg3").unwrap(), b"new", "只写名字：补丁包优先");
        assert_eq!(one(&mut g, "m.kcs").unwrap(), b"k");
        assert_eq!(one(&mut g, "kcs.int/a.hg3").unwrap(), b"9");
        // 两个封包里都有、补丁包里没有：报错，列出写法。
        let e = format!("{:#}", one(&mut g, "a.hg3").unwrap_err());
        assert!(e.contains("image.int/a.hg3") && e.contains("kcs.int/a.hg3"), "{e}");
        for bad in ["nope.hg3", "image:nope", "none.int", "image:x/y", "image.int/zz"] {
            assert!(one(&mut g, bad).is_err(), "{bad}");
        }
        // 整个类别：有 update 的、有同名散文件的成员不列，列 update 和散文件。
        let all = g.targets(&["image:".to_owned()], &["hg3"]).unwrap();
        let mut got: Vec<Vec<u8>> = all.iter().map(|t| t.read().unwrap()).collect();
        got.sort();
        assert_eq!(got, [b"1".to_vec(), b"loose".to_vec(), b"new".to_vec()]);
        // 整个游戏：有 update 的不列。
        assert_eq!(g.targets(&[], &["hg3"]).unwrap().len(), 4);
        // 同一个写两次只处理一次。
        assert_eq!(g.targets(&["image:a".to_owned(), "image.int/a.hg3".to_owned()], &[]).unwrap().len(), 1);
    }

    #[test]
    fn image_list_is_text_mapping_not_an_int_archive() {
        let (_tmp, mut game) = game("image-list");
        let root = game.root.clone().unwrap();
        std::fs::write(
            root.join("config").join("startup.xml"),
            "<document><INT><int00><name>image</name><int>image.lst</int><ext>hg3</ext><dir>image</dir></int00></INT></document>",
        )
        .unwrap();
        std::fs::write(root.join("image.lst"), b"image\\bgimage/image_bg.int\r\nimage\\evimage/image_ev.int\r\n").unwrap();
        std::fs::remove_file(root.join("image").join("b.hg3")).unwrap();
        std::fs::write(root.join("image_bg.int"), kif(&[("p.hg3", b"base")])).unwrap();
        std::fs::write(root.join("image_ev.int"), kif(&[("ev.hg3", b"event")])).unwrap();
        let refs = category_archives(&root, load_vpaths(&root).unwrap().find("image").unwrap()).unwrap();
        assert_eq!(
            refs.iter().map(|(prefix, p)| (prefix.as_str(), file_name(p))).collect::<Vec<_>>(),
            [("bgimage\\", "image_bg.int".to_owned()), ("evimage\\", "image_ev.int".to_owned())]
        );
        assert_eq!(one(&mut game, "image:bgimage/p").unwrap(), b"new", "补丁包优先");
        assert_eq!(one(&mut game, "image:evimage/ev").unwrap(), b"event");
        assert!(one(&mut game, "image:missing/ev").is_err());
        assert_eq!(game.targets(&["image:".to_owned()], &["hg3"]).unwrap().len(), 2);
    }

    #[test]
    fn broken_archives_fail_the_command() {
        let (_tmp, mut g) = game("broken");
        let root = g.root.clone().unwrap();
        std::fs::write(root.join("zz.int"), b"KIF\0\xff\xff\0\0").unwrap();
        assert_eq!(g.targets(&[], &["hg3"]).unwrap().len(), 4);
        assert!(g.task.summary().is_err(), "无法打开的封包要让命令失败");
        assert!(g.targets(&["zz.int".to_owned()], &[]).is_err());
        // 补丁包打不开：整个报错。
        let (_tmp, mut g) = game("broken-patch");
        let root = g.root.clone().unwrap();
        std::fs::write(root.join("update02.int"), b"KIF\0\xff\xff\0\0").unwrap();
        assert!(g.targets(&["image:a".to_owned()], &[]).is_err());
        assert!(read_virtual(&root, &load_vpaths(&root).unwrap(), "image:a").is_err());
    }

    #[test]
    fn repacks_accumulate_or_fail() {
        let (_tmp, mut g) = game("repack");
        let edit = |g: &mut Game, name: &str, data: &[u8]| -> Result<Vec<PathBuf>> {
            let t = g.targets(&[name.to_owned()], &[])?.remove(0);
            g.write_out(vec![(t, data.to_vec())])
        };
        let out = edit(&mut g, "image:a", b"A").unwrap().remove(0);
        edit(&mut g, "image.int/b.hg3", b"B").unwrap();
        let o = OpenInt::load(&out, None).unwrap();
        assert_eq!((o.read(0).unwrap(), o.read(1).unwrap()), (b"A".to_vec(), b"B".to_vec()));
        // 散文件按相对路径放。
        let l = edit(&mut g, "image:b", b"L").unwrap().remove(0);
        assert!(l.ends_with(r"archive\out\image\b.hg3"), "{}", l.display());
        // 已有的回封打不开、成员不同：报错，不覆盖。
        for other in [b"broken".to_vec(), kif(&[("x", b"1")])] {
            std::fs::write(&out, &other).unwrap();
            assert!(edit(&mut g, "image:a", b"Z").is_err());
            assert_eq!(std::fs::read(&out).unwrap(), other);
        }
    }

    /// 两个路径不同、名字相同的封包不能一起回封。
    #[test]
    fn same_named_archives_are_rejected() {
        let (tmp, mut g) = game("twins");
        let d = tmp.0.join("other");
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join("image.int"), kif(&[("q.hg3", b"1")])).unwrap();
        let a = g.targets(&["image:a".to_owned()], &[]).unwrap().remove(0);
        let b = g.targets(&[d.join("image.int").display().to_string()], &[]).unwrap().remove(0);
        assert!(g.write_out(vec![(a, b"x".to_vec()), (b, b"y".to_vec())]).is_err());
        assert!(!ARCHIVE_OUT.under(&tmp.0.join("work")).join("image.int").exists());
    }

    #[test]
    fn startup_xml_is_required() {
        let (_tmp, g) = game("startup");
        let root = g.root.clone().unwrap();
        assert!(load_vpaths(&root).is_ok());
        assert!(expand_save_dir(&load_vpaths(&root).unwrap(), &root).unwrap().ends_with("x\\T"));
        std::fs::write(root.join("config").join("startup.xml"), b"<INT>").unwrap();
        assert!(load_vpaths(&root).is_err());
        std::fs::remove_file(root.join("config").join("startup.xml")).unwrap();
        assert!(load_vpaths(&root).is_err());
        // `%brand%` 没写在 startup.xml 里：报错，不去猜目录。
        let t = crate::vpath::Table { save: Some("%USERPROFILE%\\%brand%\\x".into()), ..Default::default() };
        assert!(expand_save_dir(&t, &root).is_err());
        assert!(Game::new(Some(root.join("config")), None, &vnab_core::Task::silent()).is_err());
    }
}
