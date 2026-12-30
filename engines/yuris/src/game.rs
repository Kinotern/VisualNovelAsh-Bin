//! 游戏目录：找封包、密钥、工作目录，打开脚本要用的表。游戏目录只读，输出都在工作目录（默认 `<游戏>\workplace`）。

use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError, RwLock};

use anyhow::{Context, Result, bail, ensure};
use rayon::prelude::*;
use vnab_core::encoding::{self, Codepage};

use crate::assets::{self, Assets};
use crate::eris::Eris;
use crate::exe;
use crate::flow::Flow;
use crate::script::{self, Key, Script};
use crate::tables::{Commands, Label, ScriptFile, Table, Variable};
use crate::version::Version;
use crate::ypf::{self, Archive};

/// 小写扩展名（不含点；只看最后一段文件名）。
pub fn ext_of(name: &str) -> String {
    let file = name.rsplit(['\\', '/']).next().unwrap_or(name);
    file.rsplit_once('.').filter(|(s, _)| !s.is_empty()).map(|(_, e)| e.to_ascii_lowercase()).unwrap_or_default()
}

pub fn file_name(p: &Path) -> String {
    p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
}

/// 封包名去掉扩展名（工作目录里的子目录名）。
pub fn stem(p: &Path) -> String {
    p.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default()
}

/// 引擎找封包的目录名（exe 里写死：0x4649D8 在游戏目录里只往叫这个名字的子目录下走）。
pub const PAC_DIR: &str = "pac";

/// 脚本清单。
const LIST: &str = "ysbin\\yst_list.ybn";

/// Probe only .ypf candidates. Some YU-RIS games use that suffix for loose video.
pub(crate) fn ypf_prefix(p: &Path) -> Result<Option<Vec<u8>>> {
    use std::io::Read as _;
    if !p.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("ypf")) {
        return Ok(None);
    }
    let read = || trf!("无法读取 {}", "cannot read {}", p.display());
    let mut head = Vec::with_capacity(16);
    std::fs::File::open(p).with_context(read)?.take(16).read_to_end(&mut head).with_context(read)?;
    Ok(Some(head))
}

pub fn is_archive(p: &Path) -> Result<bool> {
    Ok(ypf_prefix(p)?.is_some_and(|head| ypf::is_ypf(&head)))
}

/// 一个目录里的文件和子目录，按名字排好（引擎用 FindFirstFile 列，NTFS 上就是这个次序）。
fn entries(dir: &Path) -> Result<Vec<PathBuf>> {
    let bad = || trf!("无法读取 {}", "cannot read {}", dir.display());
    let mut out: Vec<PathBuf> = std::fs::read_dir(dir).with_context(bad)?.map(|e| Ok(e.with_context(bad)?.path())).collect::<Result<_>>()?;
    out.sort_by_key(|p| file_name(p).to_uppercase());
    Ok(out)
}

/// 游戏目录里的全部封包（0x4649D8）：根目录和它下面的 `pac` 目录（只往下一层），按装入的次序。`update1..9` 最后按序号装，
/// 同一个序号有几个时用后列出来的。
pub fn archives(root: &Path, skip: Option<&Path>) -> Result<Vec<PathBuf>> {
    let mut dirs = vec![root.to_path_buf()];
    let mut out = Vec::new();
    let mut updates = BTreeMap::new();
    let mut k = 0;
    while let Some(dir) = dirs.get(k).cloned() {
        for p in entries(&dir)? {
            if p.is_dir() {
                if k == 0 && file_name(&p).eq_ignore_ascii_case(PAC_DIR) && skip != Some(p.as_path()) {
                    dirs.push(p);
                }
            } else if is_archive(&p)? {
                match update_rank(&p) {
                    0 => out.push(p),
                    n => {
                        updates.insert(n, p);
                    }
                }
            }
        }
        k += 1;
    }
    out.extend(updates.into_values());
    Ok(out)
}

/// `update1.ypf`..`update9.ypf` 的序号（越大越后装、越优先），其他封包 0。
pub fn update_rank(p: &Path) -> u32 {
    // 引擎拿名字和 `update1.ypf`…`update9.ypf` 逐个比（不分大小写）。
    let n = file_name(p).to_ascii_lowercase();
    (1..=9).find(|k| n == format!("update{k}.ypf")).unwrap_or(0)
}

/// 脚本清单里的路径（编译时写的，和正文的编码可以不同）：全部路径按 cp932 都能严格解开就是它；不能时在
/// [`CANDIDATES`] 别的里面试，唯一的才用。都定不下来时还按 cp932 读并记录探测警告，解不出的路径用编号（见 [`Sources`]）。
fn script_list(b: &[u8]) -> Result<(Vec<ScriptFile>, Option<String>)> {
    let read = |cp: Codepage| -> Result<Vec<ScriptFile>> {
        match Table::parse(b, cp)? {
            Table::Scripts { scripts, .. } => Ok(scripts),
            _ => bail!("{}", tr!("不是脚本清单", "not a script list")),
        }
    };
    let list = read(ENCODING)?;
    let raw: Vec<Vec<u8>> = list.iter().map(|s| encoding::encode(&s.path, ENCODING)).collect::<Result<_>>()?;
    let raw: Vec<&[u8]> = raw.iter().map(Vec::as_slice).collect();
    if raw.iter().all(|r| encoding::clean(r, ENCODING)) {
        return Ok((list, None));
    }
    let others: Vec<Codepage> = CANDIDATES.iter().copied().filter(|c| *c != ENCODING).collect();
    match encoding::probe(&raw, &others, |_| true) {
        Ok(cp) => Ok((read(cp)?, None)),
        Err(e) => Ok((
            list,
            Some(trf!(
                "脚本清单路径编码无法确定，已按 cp932 读取并以编号代替无法解码的路径：{e:#}",
                "could not determine script list path encoding; using cp932 and numeric IDs for undecodable paths: {e:#}"
            )),
        )),
    }
}

/// 路径能不能当文件名用（禁止 Windows 非法字符、控制字符、段尾点/空格与保留设备名）。
fn usable(path: &str) -> bool {
    !path.is_empty() && path.split('\\').all(|p| vnab_core::fsx::check_path_part(p).is_ok())
}

/// 脚本的源文件路径：封包里只有编号（`ysbin\yst00025.ybn`），路径在脚本清单 `yst_list.ybn` 里
/// （`data\script\eris\es_spdef.yst`）。给人看的地方、导出的文本都用它。
#[derive(Debug, Default)]
pub struct Sources {
    map: HashMap<u32, String>,
    pub fallback_warning: Option<String>,
}

impl Sources {
    fn new(list: &[ScriptFile], fallback_warning: Option<String>) -> Self {
        let mut seen = HashSet::new();
        let mut map = HashMap::new();
        for s in list {
            let path = s.path.replace('/', "\\");
            let path = path.trim_matches('\\');
            // 不能当文件名的、按引擎的编码解不出的、和别的重名的、会和表混起来的：还用编号。
            if usable(path) && !crate::chars::undecodable(path) && ext_of(path) != "ybn" && seen.insert(text_name(path).to_lowercase()) {
                map.entry(s.id).or_insert_with(|| path.to_owned());
            }
        }
        Self { map, fallback_warning }
    }

    /// 清单里的路径；没有、不能用的是 None。
    pub fn path(&self, id: u32) -> Option<&str> {
        self.map.get(&id).map(String::as_str)
    }

    /// 成员的显示路径（非脚本时零分配借用原路径）。
    pub(crate) fn shown_cow<'a>(&self, member: &'a str) -> Cow<'a, str> {
        let Some(path) = assets::script_id(member).and_then(|id| self.path(id)) else { return Cow::Borrowed(member) };
        Cow::Owned(match member.rsplit_once(['\\', '/']) {
            Some((dir, _)) => format!("{dir}\\{path}"),
            None => path.to_owned(),
        })
    }

    /// 成员的显示路径：脚本是 `ysbin\<源文件路径>`，其他成员是它自己的名字。
    pub fn shown(&self, member: &str) -> String {
        self.shown_cow(member).into_owned()
    }

    /// 成员导出的文本的文件名。
    pub fn text(&self, member: &str) -> String {
        match assets::script_id(member).and_then(|id| self.path(id)) {
            Some(_) => text_name(&self.shown(member)),
            None => format!("{member}.txt"),
        }
    }
}

/// 源文件本来就是 `.txt` 的不再加一层。
fn text_name(path: &str) -> String {
    if ext_of(path) == "txt" { path.to_owned() } else { format!("{path}.txt") }
}

/// 原版引擎的编码：双字节字符的表是 cp932 的（555 版 0x59B4C0，455、462、554 版同），编译器写的名字（产品名、
/// 封包成员名、脚本清单）都是它。正文的编码见 [`Game::encoding`]。
pub const ENCODING: Codepage = Codepage::Cp932;

/// 读取编码 `auto` 逐个试的：引擎按首字节的表认双字节字符，这几种是能写成这种表的东亚编码（cp932 在前）。
pub const CANDIDATES: [Codepage; 5] = [Codepage::Cp932, Codepage::Gbk, Codepage::Gb18030, Codepage::Big5, Codepage::Cp949];

/// 一套脚本要用的东西：密钥、命令表、标签、脚本清单、框架定义。
pub struct Scripts {
    pub key: Key,
    pub commands: Commands,
    pub labels: Vec<Label>,
    /// 变量表（ysv.ybn），按文件里的顺序。
    pub variables: Vec<Variable>,
    /// yst.ybn 的变量数（原值；引擎按它 + 1 分配变量记录，555 版 0x463178）。
    pub var_count: u32,
    pub list: Vec<ScriptFile>,
    pub eris: Eris,
    /// 字符串的去向。
    pub flow: Flow,
    pub version: &'static Version,
    /// 读取编码：指定的，没指定就是 [`ENCODING`]。
    pub cp: Codepage,
    /// 字符表的变量编号（见 [`crate::chars`]）。
    pub chars: u16,
    /// 解开的脚本，按编号。
    pub scripts: Vec<(u32, Script)>,
    /// 脚本编号 → `scripts` 下标（O(1) 查找）。
    by_id: HashMap<u32, usize>,
    /// 脚本编号 → 源文件路径（O(1) 查找）。
    source_by_id: HashMap<u32, String>,
    /// 脚本编号 → 排序好的 `(指令序号, 标签名)`（O(1) 查找）。
    labels_by_script: HashMap<u32, Vec<(u32, String)>>,
    /// 跨脚本共享的 `Flow::targets(label, param, api)` 记忆化缓存。
    api_targets_cache: RwLock<crate::eris::TargetCache>,
}

/// 引擎启动时都要有的表（没有就是错误 104060）。
const TABLES: [&str; 5] = ["ysbin\\ysc.ybn", "ysbin\\ysl.ybn", LIST, "ysbin\\ysv.ybn", "ysbin\\yst.ybn"];

const ANALYSIS_CACHE_NS: vnab_core::cache::Scope<'static> = vnab_core::cache::Scope::engine("yuris", vnab_core::cache::kind::ANALYSIS);
const PROBE_CACHE_MAGIC: &[u8; 8] = b"VYURPRB1";
const ERIS_CACHE_MAGIC: &[u8; 8] = b"VYURERI1";
const FLOW_CACHE_MAGIC: &[u8; 8] = b"VYURFLW1";

/// 构建 [`Scripts`] 时的缓存句柄（磁盘键、所属游戏目录与已就绪的内存 `Eris`）。
struct ScriptsCache<'a> {
    eris_key: Option<&'a str>,
    flow_key: Option<&'a str>,
    source: &'a Path,
    cached_eris: Option<Arc<Eris>>,
}

impl Scripts {
    fn from_parsed(
        commands: Commands, key: Key, scripts: Vec<(u32, Script)>, table: impl Fn(&str) -> Result<Option<Vec<u8>>>, cp: Codepage, cache: ScriptsCache<'_>,
        task: &vnab_core::Task,
    ) -> Result<Self> {
        task.check()?;
        let need = |n: &str| table(n)?.with_context(|| trf!("游戏里没有 {n}（引擎的错误 104060）", "the game has no {n} (engine error 104060)"));
        let parse = |n: &str| Table::parse(&need(n)?, cp).with_context(|| n.to_owned());
        let Table::Stats { version, variables: var_count, .. } = parse("ysbin\\yst.ybn")? else {
            bail!("{}", tr!("yst.ybn 不是脚本统计", "yst.ybn is not a statistics table"))
        };
        let version = Version::of(version)?;
        let Table::Labels { labels, .. } = parse("ysbin\\ysl.ybn")? else { bail!("{}", tr!("ysl.ybn 不是标签表", "ysl.ybn is not a label table")) };
        let Table::Variables { variables, .. } = parse("ysbin\\ysv.ybn")? else {
            bail!("{}", tr!("ysv.ybn 不是变量表", "ysv.ybn is not a variable table"))
        };
        let chars = crate::chars::find(&variables, version)?;
        let (list, _) = script_list(&need(LIST)?).context("yst_list.ybn")?;
        for (id, s) in &scripts {
            ensure!(
                s.version == version.number,
                "{}",
                trf!("脚本 {id} 的版本是 {}，引擎要 {}", "script {id} has version {}, the engine needs {}", s.version, version.number)
            );
        }
        task.check()?;
        let eris = if let Some(e) = cache.cached_eris {
            (*e).clone()
        } else if let Some(k) = cache.eris_key
            && let Some(raw) = vnab_core::cache::read_bytes(ANALYSIS_CACHE_NS, k, ERIS_CACHE_MAGIC)
            && let Some(e) = Eris::from_cache_bytes(&raw)
        {
            e
        } else {
            let e = Eris::collect(&scripts, &commands, &labels, version, cp)?;
            if let Some(k) = cache.eris_key {
                let _ = vnab_core::cache::write_bytes_for(ANALYSIS_CACHE_NS, k, ERIS_CACHE_MAGIC, &e.to_cache_bytes(), cache.source);
            }
            e
        };
        task.check()?;
        let flow = if let Some(k) = cache.flow_key
            && let Some(raw) = vnab_core::cache::read_bytes(ANALYSIS_CACHE_NS, k, FLOW_CACHE_MAGIC)
            && let Some(f) = Flow::from_cache_bytes(&raw)
        {
            f
        } else {
            let refs: Vec<(u32, &Script)> = scripts.iter().map(|(id, s)| (*id, s)).collect();
            let f = Flow::build_with_task(&refs, &commands, &labels, version, cp, task)?;
            if let Some(k) = cache.flow_key {
                let _ = vnab_core::cache::write_bytes_for(ANALYSIS_CACHE_NS, k, FLOW_CACHE_MAGIC, &f.to_cache_bytes(), cache.source);
            }
            f
        };
        let by_id: HashMap<u32, usize> = scripts.iter().enumerate().map(|(idx, (id, _))| (*id, idx)).collect();
        let mut source_by_id: HashMap<u32, String> = HashMap::with_capacity(list.len());
        for s in &list {
            source_by_id.entry(s.id).or_insert_with(|| s.path.clone());
        }
        let mut labels_by_script: HashMap<u32, Vec<(u32, String)>> = HashMap::new();
        for l in &labels {
            labels_by_script.entry(u32::from(l.script)).or_default().push((l.instruction, l.name.clone()));
        }
        for v in labels_by_script.values_mut() {
            v.sort();
        }
        Ok(Self {
            key,
            commands,
            labels,
            variables,
            var_count,
            list,
            eris,
            flow,
            version,
            cp,
            chars,
            scripts,
            by_id,
            source_by_id,
            labels_by_script,
            api_targets_cache: RwLock::new(HashMap::new()),
        })
    }

    fn load(
        scripts: &[(u32, Vec<u8>)], table: impl Fn(&str) -> Result<Option<Vec<u8>>>, keys: &Keys, key_ov: &KeyOverride, cp: Codepage, cache: ScriptsCache<'_>,
        task: &vnab_core::Task,
    ) -> Result<Self> {
        task.check()?;
        let need = |n: &str| table(n)?.with_context(|| trf!("游戏里没有 {n}（引擎的错误 104060）", "the game has no {n} (engine error 104060)"));
        let commands = Commands::parse(&need("ysbin\\ysc.ybn")?).context("ysc.ybn")?;
        let (key, parsed) = keys.resolve_and_parse(scripts, &commands, key_ov)?;
        Self::from_parsed(commands, key, parsed, table, cp, cache, task)
    }

    /// 取译文用的上下文。
    pub fn message(&self, id: u32) -> crate::msg::Cx<'_> {
        crate::msg::Cx { commands: &self.commands, eris: &self.eris, flow: &self.flow, id, cp: self.cp, chars: self.chars }
    }

    /// 解开的一个脚本。
    pub fn script(&self, id: u32) -> Option<&Script> {
        self.by_id.get(&id).and_then(|&i| self.scripts.get(i)).map(|s| &s.1)
    }

    /// 一个脚本里的标签：(指令序号, 名字)，按位置。
    pub fn labels_of(&self, id: u32) -> Vec<(u32, String)> {
        self.labels_by_script.get(&id).cloned().unwrap_or_default()
    }

    /// 源文件名；清单里没有的是空的。
    pub fn source(&self, id: u32) -> &str {
        self.source_by_id.get(&id).map_or("", String::as_str)
    }

    /// 按 `(label, param)` 跨脚本记忆化查询 `Flow::targets(..., api)`。
    pub(crate) fn api_targets(&self, label: &str, n: u8) -> Vec<crate::flow::Target> {
        if let Some(hit) = self.api_targets_cache.read().unwrap_or_else(PoisonError::into_inner).get(label).and_then(|m| m.get(&n)) {
            return hit.clone();
        }
        let list = self.flow.targets(label, n, &|l, m| crate::eris::api(l, m).is_some());
        self.api_targets_cache.write().unwrap_or_else(PoisonError::into_inner).entry(label.to_owned()).or_default().insert(n, list.clone());
        list
    }
}

/// 封包自己的脚本清单。
fn list_in(a: &Archive) -> Result<Option<(Vec<ScriptFile>, Option<String>)>> {
    let Some(i) = a.index.find(LIST) else { return Ok(None) };
    Ok(Some(script_list(&a.read(i)?).with_context(|| format!("{}\\{LIST}", a.name()))?))
}

/// 脚本密钥覆盖方式（GUI 设置或命令行 `--product` 动态覆盖，无需重开游戏）。
#[derive(Debug, Clone, PartialEq, Eq, Hash, Default)]
pub enum KeyOverride {
    /// 沿用打开游戏时的默认策略（CLI `--product` > exe 产品名 > 脚本已知明文）。
    #[default]
    Default,
    /// 指定产品名（CP932 字节），以其 CRC32 为密钥。
    Product(Vec<u8>),
    /// 忽略 exe，直接从脚本里读取密钥（适用于加壳或替换过 exe 的游戏）。
    FromScripts,
    /// 直接指定 4 字节密钥（高字节在前）。
    RawKey(Key),
}

/// 哪一套脚本：封包序号（None = 合并后的整个游戏）、读取编码、密钥覆盖。
type Which = (Option<usize>, Codepage, KeyOverride);

/// `probe` 已并行验证并解好的整套脚本，直接移交给随后的 [`Game::scripts_with`]，避免再次读包和解析。
struct ParsedGame {
    commands: Commands,
    key: Key,
    scripts: Vec<(u32, Script)>,
}

/// 密钥的来源：指定的产品名，和各个 exe 里的（还有 exe 里的双字节字符表）。
struct Keys {
    given: Option<Vec<u8>>,
    engines: exe::Engines,
}

impl Keys {
    fn resolve_and_parse(&self, scripts: &[(u32, Vec<u8>)], commands: &Commands, key_ov: &KeyOverride) -> Result<(Key, Vec<(u32, Script)>)> {
        let res = match key_ov {
            KeyOverride::Default => {
                script::find_key_and_parse_with_license(scripts, commands, self.given.as_deref(), &self.engines.products, &self.engines.license_keys)
            }
            KeyOverride::Product(name) => {
                script::find_key_and_parse_with_license(scripts, commands, Some(name.as_slice()), &self.engines.products, &self.engines.license_keys)
            }
            KeyOverride::FromScripts => script::find_key_and_parse_with_license(scripts, commands, None, &[], &[]),
            KeyOverride::RawKey(k) => {
                let parsed = script::verify_and_parse(scripts, *k, commands)
                    .with_context(|| trf!("指定的脚本密钥 {} 不匹配脚本", "specified script key {} does not fit the scripts", crate::io::hex(k)))?;
                Ok((*k, parsed))
            }
        };
        if let Err(err) = res {
            if !self.engines.warnings.is_empty() {
                return Err(err).with_context(|| {
                    trf!("扫描引擎主程序时发生脱壳/读取错误：{}", "unpack/read errors while scanning executables: {}", self.engines.warnings.join("; "))
                });
            }
            return Err(err);
        }
        res
    }
}

/// 一个打开的游戏。
pub struct Game {
    pub root: PathBuf,
    pub work: PathBuf,
    pub assets: Arc<Assets>,
    scripts: Mutex<HashMap<Which, Arc<Scripts>>>,
    /// ERIS 框架定义（供图库等无需全量数据流分析的场景直接复用，不触发 [`Flow::build`]）。
    eris: Mutex<HashMap<(Codepage, KeyOverride), Arc<Eris>>>,
    /// `probe` 解完脚本后暂存，供紧随其后的 `eris_with_task` / `scripts_with_task` 直接接管。
    parsed_game: Mutex<HashMap<KeyOverride, ParsedGame>>,
    /// 封包序号 → 脚本的源文件路径。
    sources: Mutex<HashMap<Option<usize>, Arc<Sources>>>,
    keys: Keys,
    /// 试出来的读取编码（按密钥覆盖分别缓存）。
    encoding: Mutex<HashMap<KeyOverride, Codepage>>,
}

impl Game {
    /// `root` 为空时用当前目录。
    pub fn open(root: Option<PathBuf>, work: Option<PathBuf>) -> Result<Self> {
        Self::open_with(root, work, None)
    }

    /// `product`：指定的产品名（脚本密钥用）。
    pub fn open_with(root: Option<PathBuf>, work: Option<PathBuf>, product: Option<&str>) -> Result<Self> {
        Self::open_task(root, work, product, &vnab_core::Task::silent())
    }

    /// [`Self::open_with`]，读封包索引（每个封包一格，细节是封包名）、读 exe 找脚本密钥都报进度，能取消。
    pub fn open_task(root: Option<PathBuf>, work: Option<PathBuf>, product: Option<&str>, task: &vnab_core::Task) -> Result<Self> {
        let root = match root {
            Some(r) => r,
            None => std::env::current_dir()?,
        };
        let work = work.unwrap_or_else(|| vnab_core::workplace::default_for(&root));
        let paths = archives(&root, Some(&work))?;
        if paths.is_empty() {
            bail!(
                "{}",
                trf!(
                    "{} 不是 YU-RIS 游戏目录（里面和 pac 子目录里都没有 *.ypf），用 -g 指定",
                    "{} is not a YU-RIS game folder (no *.ypf in it or its pac subfolder); use -g",
                    root.display()
                )
            );
        }
        crate::fsx::protect(&root);
        task.stage(tr!("读封包索引", "Reading archive indexes"), paths.len() as u64);
        let list: Vec<Arc<Archive>> = paths
            .par_iter()
            .map(|p| {
                task.check()?;
                task.detail(p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default());
                let arc = Arc::new(Archive::open(p)?);
                task.advance(1);
                Ok(arc)
            })
            .collect::<Result<_>>()?;
        let assets = Arc::new(Assets::new(&root, list)?);
        let given = product.map(|p| encoding::encode(p, ENCODING)).transpose()?;
        task.check()?;
        let engines = if assets.archive_only() || assets.config_version == Version::MEDIA_ONLY {
            exe::Engines::default()
        } else {
            task.stage(tr!("读 exe 找脚本密钥", "Reading the exe for script keys"), 0);
            exe::scan(&root, &CANDIDATES)?
        };
        let keys = Keys { given, engines };
        task.end_quiet();
        Ok(Self {
            root,
            work,
            assets,
            scripts: Mutex::new(HashMap::new()),
            eris: Mutex::new(HashMap::new()),
            parsed_game: Mutex::new(HashMap::new()),
            sources: Mutex::new(HashMap::new()),
            keys,
            encoding: Mutex::new(HashMap::new()),
        })
    }

    fn stamp_base(&self, kind: &str, arc: Option<usize>, key_ov: &KeyOverride) -> Option<vnab_core::cache::Stamp> {
        let mut s = vnab_core::cache::Stamp::new(kind, 1);
        s.module();
        s.path(&self.root);
        s.bool(self.assets.loose_first);
        match arc {
            Some(a) => {
                s.bool(true);
                s.u64(a as u64);
                let arc_ref = self.assets.archives.get(a)?;
                if !s.file(&arc_ref.path) {
                    return None;
                }
            }
            None => {
                s.bool(false);
                s.u64(self.assets.archives.len() as u64);
                for a in &self.assets.archives {
                    if !s.file(&a.path) {
                        return None;
                    }
                }
                let loose = self.assets.loose_names("ysbin").ok()?;
                s.u64(loose.len() as u64);
                for name in &loose {
                    s.str(name);
                    let p = name.split('\\').fold(self.root.clone(), |p, part| p.join(part));
                    if !s.file(&p) {
                        return None;
                    }
                }
            }
        }
        match key_ov {
            KeyOverride::Default => {
                s.u64(0);
            }
            KeyOverride::Product(name) => {
                s.u64(1);
                s.bytes(name);
            }
            KeyOverride::FromScripts => {
                s.u64(2);
            }
            KeyOverride::RawKey(k) => {
                s.u64(3);
                s.bytes(k);
            }
        }
        match &self.keys.given {
            Some(g) => {
                s.bool(true);
                s.bytes(g);
            }
            None => {
                s.bool(false);
            }
        }
        s.u64(self.keys.engines.products.len() as u64);
        for (name, prod) in &self.keys.engines.products {
            s.str(name);
            s.bytes(prod);
        }
        s.u64(self.keys.engines.license_keys.len() as u64);
        for (name, key) in &self.keys.engines.license_keys {
            s.str(name);
            s.bytes(key);
        }
        s.u64(self.keys.engines.tables.len() as u64);
        for (name, cps) in &self.keys.engines.tables {
            s.str(name);
            s.u64(cps.len() as u64);
            for cp in cps {
                s.str(cp.name());
            }
        }
        Some(s)
    }

    fn probe_cache_key(&self, key_ov: &KeyOverride) -> Option<String> {
        Some(self.stamp_base("yuris-probe", None, key_ov)?.finish_hex())
    }

    fn eris_cache_key(&self, arc: Option<usize>, cp: Codepage, key_ov: &KeyOverride) -> Option<String> {
        let mut s = self.stamp_base("yuris-eris", arc, key_ov)?;
        s.str(cp.name());
        s.str(vnab_core::i18n::lang_code());
        Some(s.finish_hex())
    }

    fn flow_cache_key(&self, arc: Option<usize>, cp: Codepage, key_ov: &KeyOverride) -> Option<String> {
        let mut s = self.stamp_base("yuris-flow", arc, key_ov)?;
        s.str(cp.name());
        Some(s.finish_hex())
    }

    /// 工作目录里的一个位置（[`vnab_core::workplace`]）。
    pub fn at(&self, d: vnab_core::workplace::Dir) -> PathBuf {
        d.under(&self.work)
    }

    /// 游戏里叫 `key`（封包名去掉扩展名，工作目录里的 `<封包>`，不分大小写）的封包。
    pub fn archive_by_key(&self, key: &str) -> Option<usize> {
        self.assets.archives.iter().position(|a| stem(&a.path).eq_ignore_ascii_case(key))
    }

    /// 读取编码：指定的；没指定（`auto`）就试：一种编码“匹配”= 全部正文（`WORD`）都能严格解开（没有非法字节），
    /// 而且引擎 exe 里找得到双字节字符表时有一个是这种编码的。原版引擎的 cp932 匹配就是它；不匹配（译过的游戏）
    /// 再逐个试 [`CANDIDATES`] 里别的，只有一种匹配才用，否则报错，用 `--read` 指定。
    pub fn encoding(&self, read: Option<Codepage>) -> Result<Codepage> {
        self.encoding_with(read, &KeyOverride::Default)
    }

    /// 同 [`Self::encoding`]，支持传入脚本密钥覆盖。
    pub fn encoding_with(&self, read: Option<Codepage>, key_ov: &KeyOverride) -> Result<Codepage> {
        self.encoding_with_task(read, key_ov, &vnab_core::Task::silent())
    }

    /// 同 [`Self::encoding_with`]，支持在探测过程中响应 [`vnab_core::Task`] 取消请求。
    pub fn encoding_with_task(&self, read: Option<Codepage>, key_ov: &KeyOverride, task: &vnab_core::Task) -> Result<Codepage> {
        if let Some(cp) = read {
            return Ok(cp);
        }
        if self.assets.archive_only() || self.assets.config_version == Version::MEDIA_ONLY {
            return Ok(ENCODING);
        }
        if let Some(&cp) = self.encoding.lock().unwrap_or_else(PoisonError::into_inner).get(key_ov) {
            return Ok(cp);
        }
        let cp = self.probe(key_ov, task)?;
        self.encoding.lock().unwrap_or_else(PoisonError::into_inner).insert(key_ov.clone(), cp);
        Ok(cp)
    }

    fn probe(&self, key_ov: &KeyOverride, task: &vnab_core::Task) -> Result<Codepage> {
        task.check()?;
        let cache_key = self.probe_cache_key(key_ov);
        if let Some(k) = cache_key.as_deref()
            && let Some(raw) = vnab_core::cache::read_bytes(ANALYSIS_CACHE_NS, k, PROBE_CACHE_MAGIC)
            && let Ok(name) = std::str::from_utf8(&raw)
            && let Ok(cp) = Codepage::parse(name)
        {
            return Ok(cp);
        }
        let commands = Commands::parse(&self.assets.read("ysbin\\ysc.ybn")?.context("ysbin\\ysc.ybn")?).context("ysc.ybn")?;
        let list = self.assets.scripts()?;
        let raw: Vec<(u32, Vec<u8>)> = list
            .par_iter()
            .map(|(id, s)| {
                task.check()?;
                Ok((*id, self.assets.read_source(s)?))
            })
            .collect::<Result<_>>()?;
        task.check()?;
        let (key, parsed) = self.keys.resolve_and_parse(&raw, &commands, key_ov)?;
        let cp = {
            let samples: Vec<&[u8]> = parsed
                .iter()
                .flat_map(|(_, s)| {
                    s.each().filter(|(_, i, _, _)| commands.name(i.op) == Some("WORD")).flat_map(|(_, _, _, args)| args.iter().filter_map(|a| s.value(a)))
                })
                .collect();
            let tables: Vec<Codepage> = self.keys.engines.tables.iter().flat_map(|t| t.1.iter().copied()).collect();
            let shown = || {
                let list: Vec<String> = self
                    .keys
                    .engines
                    .tables
                    .iter()
                    .map(|(f, t)| match t.as_slice() {
                        [] => trf!("{f}：没找到", "{f}: not found"),
                        t => format!("{f}: {}", t.iter().map(|c| c.name()).collect::<Vec<_>>().join("/")),
                    })
                    .collect();
                if list.is_empty() { tr!("没有引擎 exe", "no engine executable").to_owned() } else { list.join(tr!("，", ", ")) }
            };
            let fits = |cp: Codepage| tables.is_empty() || tables.contains(&cp);
            // 先看原版引擎的 cp932：正文都解得开、exe 的表没有全都不是它，就是它（日文正文用 GBK 等也常能解开，
            // 不先认它就分不开）。被数据否定了才在别的里面试，唯一才认。
            // exe 的表在这里先筛（`encoding::probe` 只有一种解得开、或几种解出来一样时不再调核对）。
            if fits(ENCODING) && samples.par_iter().all(|s| encoding::clean(s, ENCODING)) {
                ENCODING
            } else {
                let others: Vec<Codepage> = CANDIDATES.iter().copied().filter(|c| *c != ENCODING && fits(*c)).collect();
                encoding::probe(&samples, &others, |_| true).with_context(|| {
                    trf!(
                        "读取编码 auto：正文不是 cp932，按全部正文和引擎 exe 的双字节字符表（{}）试别的，定不下来；用 --read（界面里是读取编码）指定",
                        "read encoding auto: the message text is not cp932, and trying others with all message text and the double-byte tables of the engine executables ({}) does not settle it; give it with --read (Read encoding in the GUI)",
                        shown()
                    )
                })?
            }
        };
        if let Some(k) = cache_key.as_deref() {
            let _ = vnab_core::cache::write_bytes_for(ANALYSIS_CACHE_NS, k, PROBE_CACHE_MAGIC, cp.name().as_bytes(), &self.root);
        }
        self.parsed_game.lock().unwrap_or_else(PoisonError::into_inner).insert(key_ov.clone(), ParsedGame { commands, key, scripts: parsed });
        Ok(cp)
    }

    /// 仅解析并返回 ERIS 框架定义（供图库浏览等不依赖 [`Flow`] 的场景使用，跳过全量跨过程数据流分析）。
    pub fn eris_with_task(&self, read: Option<Codepage>, key_ov: &KeyOverride, task: &vnab_core::Task) -> Result<Arc<Eris>> {
        task.check()?;
        let cp = self.encoding_with_task(read, key_ov, task)?;
        let mem_key = (cp, key_ov.clone());
        if let Some(hit) = self.eris.lock().unwrap_or_else(PoisonError::into_inner).get(&mem_key) {
            return Ok(hit.clone());
        }
        if let Some(s) = self.scripts.lock().unwrap_or_else(PoisonError::into_inner).get(&(None, cp, key_ov.clone())).cloned() {
            let e = Arc::new(s.eris.clone());
            let mut map = self.eris.lock().unwrap_or_else(PoisonError::into_inner);
            return Ok(map.entry(mem_key).or_insert(e).clone());
        }
        let cache_key = self.eris_cache_key(None, cp, key_ov);
        if let Some(k) = cache_key.as_deref()
            && let Some(raw) = vnab_core::cache::read_bytes(ANALYSIS_CACHE_NS, k, ERIS_CACHE_MAGIC)
            && let Some(e) = Eris::from_cache_bytes(&raw)
        {
            let mut map = self.eris.lock().unwrap_or_else(PoisonError::into_inner);
            return Ok(map.entry(mem_key).or_insert_with(|| Arc::new(e)).clone());
        }
        task.check()?;
        let pg = match self.parsed_game.lock().unwrap_or_else(PoisonError::into_inner).remove(key_ov) {
            Some(pg) => pg,
            None => {
                let need =
                    |n: &str| self.assets.read(n)?.with_context(|| trf!("游戏里没有 {n}（引擎的错误 104060）", "the game has no {n} (engine error 104060)"));
                let commands = Commands::parse(&need("ysbin\\ysc.ybn")?).context("ysc.ybn")?;
                let list = self.assets.scripts()?;
                let raw: Vec<(u32, Vec<u8>)> = list
                    .par_iter()
                    .map(|(id, s)| {
                        task.check()?;
                        Ok((*id, self.assets.read_source(s)?))
                    })
                    .collect::<Result<_>>()?;
                task.check()?;
                let (key, scripts) = self.keys.resolve_and_parse(&raw, &commands, key_ov)?;
                ParsedGame { commands, key, scripts }
            }
        };
        let collected = (|| -> Result<Eris> {
            task.check()?;
            let need = |n: &str| self.assets.read(n)?.with_context(|| trf!("游戏里没有 {n}（引擎的错误 104060）", "the game has no {n} (engine error 104060)"));
            let parse = |n: &str| Table::parse(&need(n)?, cp).with_context(|| n.to_owned());
            let Table::Stats { version, .. } = parse("ysbin\\yst.ybn")? else {
                bail!("{}", tr!("yst.ybn 不是脚本统计", "yst.ybn is not a statistics table"))
            };
            let version = Version::of(version)?;
            let Table::Labels { labels, .. } = parse("ysbin\\ysl.ybn")? else { bail!("{}", tr!("ysl.ybn 不是标签表", "ysl.ybn is not a label table")) };
            for (id, s) in &pg.scripts {
                ensure!(
                    s.version == version.number,
                    "{}",
                    trf!("脚本 {id} 的版本是 {}，引擎要 {}", "script {id} has version {}, the engine needs {}", s.version, version.number)
                );
            }
            task.check()?;
            Eris::collect(&pg.scripts, &pg.commands, &labels, version, cp)
        })();
        // 归还已解密解析的脚本，以便后续需要完整 `Scripts` 时避免重复读包解密。
        self.parsed_game.lock().unwrap_or_else(PoisonError::into_inner).entry(key_ov.clone()).or_insert(pg);
        let eris = collected?;
        if let Some(k) = cache_key.as_deref() {
            let _ = vnab_core::cache::write_bytes_for(ANALYSIS_CACHE_NS, k, ERIS_CACHE_MAGIC, &eris.to_cache_bytes(), &self.root);
        }
        let mut map = self.eris.lock().unwrap_or_else(PoisonError::into_inner);
        Ok(map.entry(mem_key).or_insert_with(|| Arc::new(eris)).clone())
    }

    /// 合并后的整个游戏的脚本上下文；`read` 是读取编码（None = 试出来的，见 [`Game::encoding`]）。
    pub fn scripts(&self, read: Option<Codepage>) -> Result<Arc<Scripts>> {
        self.scripts_with(read, &KeyOverride::Default)
    }

    /// 同 [`Self::scripts`]，支持传入脚本密钥覆盖。
    pub fn scripts_with(&self, read: Option<Codepage>, key_ov: &KeyOverride) -> Result<Arc<Scripts>> {
        self.scripts_with_task(read, key_ov, &vnab_core::Task::silent())
    }

    /// 同 [`Self::scripts_with`]，支持在脚本加载与数据流分析阶段响应 [`vnab_core::Task`] 取消请求。
    pub fn scripts_with_task(&self, read: Option<Codepage>, key_ov: &KeyOverride, task: &vnab_core::Task) -> Result<Arc<Scripts>> {
        task.check()?;
        let cp = self.encoding_with_task(read, key_ov, task)?;
        let out = self.cached((None, cp, key_ov.clone()), || {
            let eris_key = self.eris_cache_key(None, cp, key_ov);
            let flow_key = self.flow_cache_key(None, cp, key_ov);
            let cached_eris = self.eris.lock().unwrap_or_else(PoisonError::into_inner).get(&(cp, key_ov.clone())).cloned();
            let cache = ScriptsCache { eris_key: eris_key.as_deref(), flow_key: flow_key.as_deref(), source: &self.root, cached_eris };
            let taken = self.parsed_game.lock().unwrap_or_else(PoisonError::into_inner).remove(key_ov);
            match taken {
                Some(pg) => Scripts::from_parsed(pg.commands, pg.key, pg.scripts, |n| self.assets.read(n), cp, cache, task),
                None => {
                    let list = self.assets.scripts()?;
                    let list: Vec<(u32, Vec<u8>)> = list
                        .par_iter()
                        .map(|(id, s)| {
                            task.check()?;
                            Ok((*id, self.assets.read_source(s)?))
                        })
                        .collect::<Result<_>>()?;
                    Scripts::load(&list, |n| self.assets.read(n), &self.keys, key_ov, cp, cache, task)
                }
            }
        })?;
        self.eris.lock().unwrap_or_else(PoisonError::into_inner).entry((cp, key_ov.clone())).or_insert_with(|| Arc::new(out.eris.clone()));
        Ok(out)
    }

    /// 一个封包里的脚本用的上下文：封包自己带着整套表时用它自己的那套，否则用整个游戏的。
    pub fn scripts_of(&self, arc: usize, read: Option<Codepage>) -> Result<Arc<Scripts>> {
        self.scripts_of_with(arc, read, &KeyOverride::Default)
    }

    /// 同 [`Self::scripts_of`]，支持传入脚本密钥覆盖。
    pub fn scripts_of_with(&self, arc: usize, read: Option<Codepage>, key_ov: &KeyOverride) -> Result<Arc<Scripts>> {
        self.scripts_of_with_task(arc, read, key_ov, &vnab_core::Task::silent())
    }

    /// 同 [`Self::scripts_of_with`]，支持在脚本加载与数据流分析阶段响应 [`vnab_core::Task`] 取消请求。
    pub fn scripts_of_with_task(&self, arc: usize, read: Option<Codepage>, key_ov: &KeyOverride, task: &vnab_core::Task) -> Result<Arc<Scripts>> {
        task.check()?;
        let a = self.archive(arc)?;
        if TABLES.iter().any(|t| a.index.find(t).is_none()) {
            return self.scripts_with_task(read, key_ov, task);
        }
        let mut arc_scripts: Vec<(u32, usize)> =
            a.index.entries.iter().enumerate().filter_map(|(i, e)| assets::script_id(e.path()).map(|id| (id, i))).collect();
        let same_tables =
            TABLES.iter().all(|t| matches!(self.assets.find(t), Some(assets::Source::Member(k, idx)) if k == arc && a.index.find(t) == Some(idx)));
        if same_tables
            && let Ok(game_scripts) = self.assets.scripts()
            && game_scripts.len() == arc_scripts.len()
            && game_scripts.iter().all(|(_, src)| matches!(src, assets::Source::Member(k, _) if *k == arc))
        {
            return self.scripts_with_task(read, key_ov, task);
        }
        let cp = self.encoding_with_task(read, key_ov, task)?;
        self.cached((Some(arc), cp, key_ov.clone()), || {
            arc_scripts.sort_by_key(|x| x.0);
            let eris_key = self.eris_cache_key(Some(arc), cp, key_ov);
            let flow_key = self.flow_cache_key(Some(arc), cp, key_ov);
            let cache = ScriptsCache { eris_key: eris_key.as_deref(), flow_key: flow_key.as_deref(), source: &self.root, cached_eris: None };
            let list: Vec<(u32, Vec<u8>)> = arc_scripts
                .par_iter()
                .map(|&(id, i)| {
                    task.check()?;
                    Ok((id, a.read(i)?))
                })
                .collect::<Result<_>>()?;
            Scripts::load(&list, |n| a.index.find(n).map(|i| a.read(i)).transpose(), &self.keys, key_ov, cp, cache, task).with_context(|| a.name())
        })
    }

    /// 脚本的源文件路径：`arc` 是封包序号（封包自己带着清单时用它的），None = 合并后的整个游戏。
    pub fn sources(&self, arc: Option<usize>) -> Result<Arc<Sources>> {
        if self.assets.archive_only() {
            return Ok(Arc::new(Sources::default()));
        }
        let own = arc.filter(|&a| self.assets.archives.get(a).is_some_and(|a| a.index.find(LIST).is_some()));
        let mut map = self.sources.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(s) = map.get(&own) {
            return Ok(s.clone());
        }
        let (list, warning) = match own.and_then(|a| self.assets.archives.get(a)) {
            Some(a) => list_in(a)?,
            None => self.assets.read(LIST)?.map(|b| script_list(&b)).transpose().context(LIST)?,
        }
        .with_context(|| trf!("游戏里没有 {LIST}", "the game has no {LIST}"))?;
        let s = Arc::new(Sources::new(&list, warning));
        map.insert(own, s.clone());
        Ok(s)
    }

    /// 同 [`Game::sources`]，封包可以不是游戏自己的（如 archive\out 里回封出来的）。
    pub fn sources_in(&self, arc: &Archive) -> Result<Arc<Sources>> {
        match (self.index_of(&arc.path), list_in(arc)?) {
            (Some(i), _) => self.sources(Some(i)),
            (None, Some((l, warning))) => Ok(Arc::new(Sources::new(&l, warning))),
            (None, None) => self.sources(None),
        }
    }

    /// 游戏目录里的引擎 exe / dll：产品名、双字节字符表。
    pub fn engines(&self) -> &exe::Engines {
        &self.keys.engines
    }

    /// 脚本密钥来自哪个 exe 里的产品名：(exe, 产品名)。
    pub fn product(&self, key: Key) -> Option<(&str, String)> {
        self.keys.engines.products.iter().find(|p| script::key_of_product(&p.1) == key).map(|(f, n)| (f.as_str(), script::name_text(n)))
    }

    fn cached(&self, key: Which, f: impl FnOnce() -> Result<Scripts>) -> Result<Arc<Scripts>> {
        if let Some(s) = self.scripts.lock().unwrap_or_else(PoisonError::into_inner).get(&key) {
            return Ok(s.clone());
        }
        let built = f()?;
        let mut map = self.scripts.lock().unwrap_or_else(PoisonError::into_inner);
        Ok(map.entry(key).or_insert_with(|| Arc::new(built)).clone())
    }

    pub fn archive(&self, i: usize) -> Result<&Arc<Archive>> {
        self.assets.archives.get(i).context(tr!("封包序号越界", "archive index out of range"))
    }

    /// 封包路径 → 序号。
    pub fn index_of(&self, path: &Path) -> Option<usize> {
        self.assets.archives.iter().position(|a| a.path == path)
    }

    /// 输入里写的封包：空 = 全部；否则是封包名（`cg`、`cg.ypf`，不分大小写）或 `.ypf` 的路径。
    pub fn pick(&self, names: &[String]) -> Result<Vec<usize>> {
        if names.is_empty() {
            return Ok((0..self.assets.archives.len()).collect());
        }
        names
            .iter()
            .map(|n| {
                let want = n.to_lowercase();
                let want = want.strip_suffix(".ypf").unwrap_or(&want);
                let by_path = self.assets.archives.iter().position(|a| a.path == Path::new(n));
                by_path
                    .or_else(|| self.assets.archives.iter().position(|a| stem(&a.path).to_lowercase() == want))
                    .with_context(|| trf!("游戏里没有封包 {n}", "no archive named {n} in the game"))
            })
            .collect()
    }

    /// 相对游戏目录的路径。
    pub fn rel(&self, p: &Path) -> String {
        p.strip_prefix(&self.root).unwrap_or(p).display().to_string()
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use crate::asm;
    use crate::assets::tests::pack;
    use crate::tables::tests::commands;
    use crate::tables::{Config, Variable};

    pub const SCENE: &str = concat!(
        ".version 555\n.encoding cp932\nLABEL SCENE\n",
        "    1  GOSUB #0:s=\"MAC.BG\", PSTR:s=\"room\"\n",
        "    1  DIALOG STR:s=\"終了しますか\"\n",
        "    2  GOSUB #0:s=\"ES.SCR.T1\", PSTR:s=\"A_L_b_01_a\"\n",
        "    3  GOSUB #0:s=\"es.SND\", PINT:i=21, PSTR2:s=\"YUR_1\", PINT3:i=-1, PINT4:i=-1, PINT5:i=-1\n",
        "    4  WORD| ユリナ「おはよう\n",
        "    4  _ #0:s=$127(239) + $127(240)\n",
        "    4  WORD| ございます」\n",
        "    4  RETURNCODE codes=[1]\n",
        "    5  GOSUB #0:s=\"es.SND\", PINT:i=1, PSTR2:s=\"朝\", PINT3:i=-1, PINT4:i=-1, PINT5:i=-1\n",
        "    6  WORD| 　地の文。\n",
        "    6  RETURNCODE from=1 codes=[0]\n",
        "    7  END\n",
    );

    /// 在临时目录里建一个“游戏”：脚本、表、图片、声音，外加一个放 update 的 update1。
    pub fn make(tag: &str) -> crate::samples::TempDir {
        let t = crate::samples::TempDir::new(tag);
        let cp = Codepage::Cp932;
        let key = script::key_of_product(b"test product");
        let c = Commands { list: commands() };
        let (defs, scene) = (asm::assemble(crate::eris::tests::DEFS, &c).unwrap(), asm::assemble(SCENE, &c).unwrap());
        // 引擎从 SYSTEM_START 开始；剧本的 `\GOSUB SCENE`（框架展开的三条）和返回。
        let filler = asm::assemble(
            concat!(
                ".version 555\n.encoding cp932\nLABEL SYSTEM_START\n",
                "1 LET s:$1007(@1008) = s:'_es.lbl.' + '1'\n",
                "1 GOSUB #0:s=\"es.SN.GSBCHK\"\n",
                "1 GO #0:s=\"SCENE\"\n",
                "LABEL _es.lbl.1\n",
                "2 WORD| 行\n",
                "2 LET i:@1008 -= i:1\n",
                "2 GO #0:s=$1007(@1008)\n",
                "2 END\n",
            ),
            &c,
        )
        .unwrap();
        let mut labels = Vec::new();
        for (id, a) in [(1u16, &defs), (2, &scene), (3, &filler)] {
            for (n, i) in &a.labels {
                labels.push(Label { name: n.clone(), instruction: *i, script: id, if_depth: 0, loop_depth: 0 });
            }
        }
        let file = |id: u32, path: &str| ScriptFile { id, path: path.into(), stamp: 0, fields: [0, 0], flags: Some(0) };
        let b = |t: Table| t.build(cp).unwrap();
        let config = Config {
            width: 640,
            height: 480,
            image_order: [1, 2, 3, 4, 5, 6, 0, 0],
            sound_order: [1, 2, 0, 0],
            options: vec![0; 9],
            title: "テスト".into(),
            ..Config::default()
        };
        let ysc = b(Table::Commands { version: 555, reserved: 0, commands: commands(), messages: vec![String::new(); 37], keys: vec![0; 256] });
        let ysl = b(Table::Labels { version: 555, labels });
        let table = Variable { id: 127, scope: 1, storage: Some(0), script: 0, ty: 3, dims: vec![256], init: Some("rpn[]".into()) };
        let ysv = b(Table::Variables { version: 555, variables: vec![table] });
        let yst = b(Table::Stats { version: 555, variables: 2000, texts: 0 });
        let list = b(Table::Scripts { version: 555, scripts: vec![file(1, "data\\scr\\def.yst"), file(2, "data\\scr\\scene.txt"), file(3, "more.txt")] });
        let cfg = b(Table::Config { version: 555, config });
        let pac = t.0.join("pac");
        pack(
            &pac.join("ysbin.ypf"),
            &[
                ("ysbin\\ysc.ybn", &ysc),
                ("ysbin\\ysl.ybn", &ysl),
                ("ysbin\\yst_list.ybn", &list),
                ("ysbin\\yscfg.ybn", &cfg),
                ("ysbin\\ysv.ybn", &ysv),
                ("ysbin\\yst.ybn", &yst),
                ("ysbin\\yst00001.ybn", &defs.script.build(key).unwrap()),
                ("ysbin\\yst00002.ybn", &scene.script.build(key).unwrap()),
                ("ysbin\\yst00003.ybn", &filler.script.build(key).unwrap()),
            ],
        );
        let p = crate::images::tests::picture();
        let png = crate::images::to_png(&p).unwrap();
        let ycg = crate::images::tests::ycg(&p, 1);
        let wav = wav();
        pack(
            &pac.join("cg.ypf"),
            &[
                ("cg\\bg\\room.png", &png),
                ("cg\\st\\L\\ch_a\\A_L_b_01_a.ycg", &ycg),
                ("cg\\st\\L\\ch_a\\A_L_b_01_a.png", &png),
                ("cg\\ev\\ev1a.png", &png),
                ("cg\\ev\\ev1b.png", &png),
                ("cgsys\\btn.png", &png),
                ("voice\\03_yur\\yur_1.wav", &wav),
                ("bgm\\m01.wav", &wav),
                ("note.txt", "メモ\r\n".as_bytes()),
            ],
        );
        pack(&pac.join("update1.ypf"), &[("cg\\bg\\room.png", &png)]);
        std::fs::write(t.0.join("engine.dll"), crate::exe::tests::with_table(cp)).unwrap();
        t
    }

    fn wav() -> Vec<u8> {
        let mut o = b"RIFF\x2c\0\0\0WAVEfmt \x10\0\0\0\x01\0\x01\0\x40\x1f\0\0\x40\x1f\0\0\x01\0\x08\0data\x08\0\0\0".to_vec();
        o.extend([128; 8]);
        o
    }

    #[test]
    fn source_paths_fall_back_to_numbers() {
        let file = |id: u32, path: &str| ScriptFile { id, path: path.into(), stamp: 0, fields: [0, 0], flags: None };
        let list = [
            file(0, "data/script/a.yst"),
            file(1, "data\\SCRIPT\\a.yst"),
            file(2, "..\\x.yst"),
            file(3, "c:\\x.yst"),
            file(4, ""),
            file(5, "ysc.ybn"),
            file(6, "1章\\b.txt"),
            file(7, "1章\\b"),
        ];
        let s = Sources::new(&list, None);
        let shown: Vec<String> = (0..8).map(|i| s.shown(&format!("ysbin\\yst{i:05}.ybn"))).collect();
        assert_eq!(shown[0], "ysbin\\data\\script\\a.yst");
        assert_eq!(shown[6], "ysbin\\1章\\b.txt");
        for i in [1, 2, 3, 4, 5, 7] {
            assert_eq!(shown[i], format!("ysbin\\yst{i:05}.ybn"));
        }
        assert_eq!(s.text("ysbin\\yst00000.ybn"), "ysbin\\data\\script\\a.yst.txt");
        assert_eq!(s.text("ysbin\\yst00007.ybn"), "ysbin\\yst00007.ybn.txt");
        // 目录带点时只看文件名段；Windows 保留设备名、非法字符、尾点空格都退回编号。
        assert_eq!((ext_of("dir.v1\\file"), ext_of("dir.v1/file.PNG"), ext_of("a\\.hidden")), (String::new(), "png".into(), String::new()));
        let bad = [file(10, "CON"), file(11, "dir\\aux.yst"), file(12, "dir\\a?b.yst"), file(13, "dir.\\a.yst"), file(14, "dir\\a ")];
        let sb = Sources::new(&bad, None);
        for i in 10..=14 {
            assert_eq!(sb.shown(&format!("ysbin\\yst{i:05}.ybn")), format!("ysbin\\yst{i:05}.ybn"), "{i}");
        }
        // 解不出、定不下来的还用编号；清单坏了报错。
        let utf8 = Table::Scripts { version: 555, scripts: vec![ScriptFile { flags: Some(0), ..file(0, "data\\选.txt") }] }.build(Codepage::Utf8).unwrap();
        let (utf8_list, warning) = script_list(&utf8).unwrap();
        assert!(warning.is_some());
        assert_eq!(Sources::new(&utf8_list, warning).shown("ysbin\\yst00000.ybn"), "ysbin\\yst00000.ybn");
        assert!(script_list(&utf8[..20]).is_err());
    }

    #[test]
    fn opens_and_reads_scripts() {
        let t = make("game");
        std::fs::write(t.0.join("x.exe"), crate::exe::tests::image(b"test product\0")).unwrap();
        let g = Game::open(Some(t.0.clone()), None).unwrap();
        assert_eq!(g.assets.archives.len(), 3);
        let s = g.scripts(None).unwrap();
        assert_eq!(s.key, script::key_of_product(b"test product"));
        assert_eq!((s.commands.op("WORD"), s.version.number, s.source(2), s.chars), (Some(9), 555, "data\\scr\\scene.txt", 127));
        assert_eq!(s.labels_of(2), [(0, "SCENE".to_owned())]);
        assert_eq!(s.eris.names.len(), 2);
        let p = g.sources(Some(1)).unwrap();
        assert!(Arc::ptr_eq(&p, &g.sources(Some(1)).unwrap()) && !Arc::ptr_eq(&g.sources(Some(0)).unwrap(), &p));
        assert_eq!(
            (p.shown("ysbin\\yst00002.ybn"), p.text("ysbin\\yst00002.ybn")),
            ("ysbin\\data\\scr\\scene.txt".into(), "ysbin\\data\\scr\\scene.txt".into())
        );
        assert_eq!((p.shown("ysbin\\ysl.ybn"), p.text("ysbin\\ysl.ybn")), ("ysbin\\ysl.ybn".into(), "ysbin\\ysl.ybn.txt".into()));
        assert_eq!(g.product(s.key), Some(("x.exe", "test product".into())));
        // update1 没有命令表：用整个游戏的；指定了读取编码的另算。
        assert!(Arc::ptr_eq(&g.scripts_of(2, None).unwrap(), &g.scripts(None).unwrap()));
        assert_eq!(g.scripts(Some(Codepage::Gbk)).unwrap().cp, Codepage::Gbk);
        assert_eq!(g.pick(&["CG".into(), "update1.ypf".into()]).unwrap(), [0, 2]);
        assert!(g.pick(&["nope".into()]).is_err());
        drop(g);
        assert!(Game::open(Some(t.0.join("none")), None).is_err());
        // exe 里的产品名和脚本对不上：报错；写明了就用写明的。
        std::fs::write(t.0.join("x.exe"), crate::exe::tests::image(b"other\0")).unwrap();
        let g = Game::open(Some(t.0.clone()), None).unwrap();
        assert!(g.scripts(None).is_err());
        drop(g);
        let g = Game::open_with(Some(t.0.clone()), None, Some("test product")).unwrap();
        g.scripts(None).unwrap();
        drop(g);
        // 没有 exe：从脚本里读。
        std::fs::remove_file(t.0.join("x.exe")).unwrap();
        let g = Game::open(Some(t.0.clone()), None).unwrap();
        assert_eq!(g.scripts(None).unwrap().key, script::key_of_product(b"test product"));
        drop(g);
        // 读取编码：正文 cp932、gbk、gb18030 都解得开。没有表、有 cp932 的表：cp932；表只有 GBK 的：cp932 被否定，
        // gbk、gb18030 解出来一样，用 gbk；表找不到（压缩过的 exe）：cp932。
        let open = || Game::open(Some(t.0.clone()), None).unwrap();
        assert_eq!(open().encoding(None).unwrap(), Codepage::Cp932);
        std::fs::write(t.0.join("engine.dll"), crate::exe::tests::with_table(Codepage::Gbk)).unwrap();
        assert_eq!(open().encoding(None).unwrap(), Codepage::Gbk);
        std::fs::write(t.0.join("other.dll"), crate::exe::tests::with_table(Codepage::Cp932)).unwrap();
        assert_eq!(open().encoding(None).unwrap(), Codepage::Cp932);
        std::fs::remove_file(t.0.join("other.dll")).unwrap();
        std::fs::write(t.0.join("engine.dll"), crate::exe::tests::image(b"test product\0")).unwrap();
        assert_eq!(open().encoding(None).unwrap(), Codepage::Cp932);
        assert_eq!(open().encoding(Some(Codepage::Big5)).unwrap(), Codepage::Big5);
    }

    /// 引擎的封包目录只有根和下面一层 pac；update 按序号，读不了的目录报错。
    #[test]
    fn archives_are_listed_like_the_engine() {
        let t = crate::samples::TempDir::new("arcs");
        for p in ["b.ypf", "pac/a.ypf", "pac/update2.ypf", "update1.ypf", "update2.ypf", "pac/pac/c.ypf", "other/d.ypf", "pac/update10.ypf", "pac/update03.ypf"]
        {
            let p = p.split('/').fold(t.0.clone(), |d, x| d.join(x));
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, b"YPF\0").unwrap();
        }
        std::fs::write(t.0.join("e.ypf"), b"no").unwrap();
        let list: Vec<String> = archives(&t.0, None).unwrap().iter().map(|p| p.strip_prefix(&t.0).unwrap().display().to_string()).collect();
        assert_eq!(list, ["b.ypf", "pac\\a.ypf", "pac\\update03.ypf", "pac\\update10.ypf", "update1.ypf", "pac\\update2.ypf"]);
        assert!(archives(&t.0.join("none"), None).is_err());
    }
}
