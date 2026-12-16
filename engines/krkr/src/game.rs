//! 游戏目录：找封包、过滤器、工作目录，Hxv4 的名字。游戏目录只读，输出都在工作目录（默认 `<游戏>\workplace`）。

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, Result, bail, ensure};
use vnab_core::Task;

use crate::kag::World;
use crate::keys::{self, Found, Scheme};
use crate::names::{self, Names};
use crate::xp3::{self, Archive};
use crate::{ops, text};

/// NEKOPARA Vol. 1/2 的 E-mote PSB 正文密钥；XP3 过滤方案经 Adler-32 校验后才使用。
const NEKOPARA_PSB_KEY: u32 = 742_877_301;

/// 小写扩展名（不含点）。
pub fn ext_of(name: &str) -> String {
    let leaf = name.rsplit(['/', '\\']).next().unwrap_or(name);
    leaf.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase()).unwrap_or_default()
}

pub fn file_name(p: &Path) -> String {
    p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
}

/// 相对游戏目录的路径，用 `/` 分隔（不在游戏目录下的是完整路径）。
pub fn rel_slash(root: &Path, p: &Path) -> String {
    p.strip_prefix(root).unwrap_or(p).to_string_lossy().replace('\\', "/")
}

/// 存储名里的文件名（`TVPExtractStorageName`：最后一个 `/`、`\`、`>` 之后）。
pub fn leaf_of(name: &str) -> &str {
    name.rsplit(['/', '\\', '>']).next().unwrap_or(name)
}

/// 封包名去掉扩展名（工作目录里的子目录名）。
pub fn stem(p: &Path) -> String {
    p.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default()
}

/// 肯定不是封包的文件，不用看开头。
fn skip(name: &str) -> bool {
    matches!(ext_of(name).as_str(), "sig" | "dll" | "tpm" | "txt" | "html" | "ini" | "url" | "ico" | "wmv" | "mpg" | "mp4")
}

/// 游戏目录和它的一层子目录里的 XP3 封包：看内容，不看扩展名（有的叫 `.bin`）。
/// 次序：`data`（引擎默认读的数据封包）最先，其他按名字（名字里的数字按大小）；启动脚本挂成自动搜索路径的封包，打开时再按挂载的先后
/// 排到最后（`autopath`）——同名成员后面的是前面的 update。
///
/// 子目录自己有本引擎的程序（[`vnab_core::engine::own_game`]：它的 exe / 插件里有引擎特征）的，是另一个游戏，
/// 它的封包不算进来（一个目录里放着几作时，各作不混在一起）。目录读不了报错。
pub fn archives(root: &Path, work: &Path) -> Result<Vec<PathBuf>> {
    fn list(dir: &Path) -> Result<Vec<PathBuf>> {
        let cannot = || trf!("无法读取目录 {}", "cannot read the folder {}", dir.display());
        let mut out = Vec::new();
        for e in std::fs::read_dir(dir).with_context(cannot)? {
            out.push(e.with_context(cannot)?.path());
        }
        Ok(out)
    }
    let xp3s = |files: Vec<PathBuf>| -> Vec<PathBuf> { files.into_iter().filter(|p| p.is_file() && !skip(&file_name(p)) && xp3::is_xp3(p)).collect() };
    let mut out = Vec::new();
    for p in list(root)? {
        if !p.is_dir() {
            out.extend(xp3s(vec![p]));
        } else if p != work && !file_name(&p).starts_with(['.', '#']) {
            let found = xp3s(list(&p)?);
            if !found.is_empty() && !vnab_core::engine::own_game(&p, &crate::engine::KrkrEngine)? {
                out.extend(found);
            }
        }
    }
    out.sort_by_key(|p| {
        let name = stem(p).to_lowercase();
        let rank = u8::from(name != "data");
        (rank, natural(&name), p.clone())
    });
    Ok(out)
}

/// 名字里的数字按大小排。
fn natural(s: &str) -> Vec<(u64, String)> {
    let mut out = Vec::new();
    let mut rest = s;
    while !rest.is_empty() {
        let digits = rest.find(|c: char| !c.is_ascii_digit()).unwrap_or(rest.len());
        let (n, tail) = rest.split_at(digits);
        let words = tail.find(|c: char| c.is_ascii_digit()).unwrap_or(tail.len());
        let (w, next) = tail.split_at(words);
        out.push((n.parse().unwrap_or(0), w.to_owned()));
        rest = next;
    }
    out
}

/// 把这个游戏的真名并进跨游戏名字池（没有新的不写）；出错写进 `notes`。
pub fn remember<A: std::borrow::Borrow<Archive>>(list: &[A], names: &Names, notes: &mut Vec<String>) {
    if let Err(e) = names::pool::path().and_then(|p| p.map(|p| names::pool::remember(list, names, &p)).transpose()) {
        notes.push(format!("{e:#}"));
    }
}

/// `.dpak` 的资源被哪些 `.dref` 引用：(`.dpak` 的文件名, 资源键)（规范化）→ [(`.dref` 成员名, 第几行)]（[`Game::dpak_refs`]）。
pub type DpakRefs = HashMap<(String, String), Vec<(String, usize)>>;

/// 单条 `.dref` 差分引用命中：`(封包下标, 成员下标, .dref 成员名)`。
pub type DrefHit = (usize, usize, String);

/// `.dref` 引用索引：除 `.dpak` 全量引用外，另记按差分行（第 2 行）反查 `.dref` 成员位置，供预览拼合差分用。
#[derive(Default, serde::Serialize, serde::Deserialize)]
struct DrefIndex {
    dpak: DpakRefs,
    dpak_diff: HashMap<(String, String), Vec<DrefHit>>,
    member_diff: HashMap<String, Vec<DrefHit>>,
}

const AUTOPATH_CACHE_MAGIC: &[u8] = b"VAUT0001";
const OVERRIDE_RULES_CACHE_MAGIC: &[u8] = b"VOVR0001";
const DREF_CACHE_MAGIC: &[u8] = b"VDRF0001";
const WORLD_CACHE_MAGIC: &[u8] = b"VWLD0001";
const EXCLUSIVE_CACHE_MAGIC: &[u8] = b"VEXC0001";

fn encoding_tag(encoding: Option<vnab_core::encoding::Codepage>) -> &'static str {
    encoding.map_or("none", vnab_core::encoding::Codepage::name)
}

fn autopath_cache_key(root: &Path, archives: &[Arc<Archive>], names: &Names, encoding: Option<vnab_core::encoding::Codepage>) -> String {
    let mut stamp = vnab_core::cache::Stamp::new("krkr-autopath", 3);
    stamp.path(root);
    stamp.str(encoding_tag(encoding));
    stamp.u64(archives.len() as u64);
    for a in archives {
        stamp.file(&a.path);
        stamp.u64(a.entries.len() as u64);
    }
    let (nf, nd) = names.counts();
    stamp.u64(nf as u64);
    stamp.u64(nd as u64);
    // 散落在根目录与 system/ 的启动脚本、修订配置及额外封包名也可能影响自动搜索路径。
    for dir in [root.to_path_buf(), root.join("system")] {
        if let Ok(rd) = std::fs::read_dir(&dir) {
            let mut loose: Vec<PathBuf> =
                rd.flatten().map(|e| e.path()).filter(|p| p.is_file() && matches!(ext_of(&file_name(p)).as_str(), "tjs" | "ini" | "xp3" | "bin")).collect();
            loose.sort();
            for p in loose {
                stamp.file(&p);
            }
        }
    }
    stamp.finish_hex()
}

fn dref_cache_key(root: &Path, archives: &[Arc<Archive>], names: &Names, encoding: Option<vnab_core::encoding::Codepage>) -> String {
    let mut stamp = vnab_core::cache::Stamp::new("krkr-dref", 2);
    stamp.path(root);
    stamp.str(encoding_tag(encoding));
    stamp.u64(archives.len() as u64);
    for a in archives {
        stamp.file(&a.path);
        stamp.u64(a.entries.len() as u64);
    }
    let (nf, nd) = names.counts();
    stamp.u64(nf as u64);
    stamp.u64(nd as u64);
    stamp.finish_hex()
}

fn scripts_cache_key(
    namespace: &str, version: u32, root: &Path, archives: &[Arc<Archive>], names: &Names, encoding: Option<vnab_core::encoding::Codepage>, with_lang: bool,
) -> String {
    let mut stamp = vnab_core::cache::Stamp::new(namespace, version);
    stamp.path(root);
    stamp.str(encoding_tag(encoding));
    if with_lang {
        stamp.str(vnab_core::i18n::lang_code());
    }
    stamp.u64(archives.len() as u64);
    for a in archives {
        stamp.file(&a.path);
        stamp.u64(a.entries.len() as u64);
    }
    let (nf, nd) = names.counts();
    stamp.u64(nf as u64);
    stamp.u64(nd as u64);
    stamp.finish_hex()
}

fn may_contain_prof(bytes: &[u8], encoding: Option<vnab_core::encoding::Codepage>) -> bool {
    if bytes.starts_with(&[0xFE, 0xFE]) {
        return true;
    }
    if bytes.starts_with(&[0xFF, 0xFE]) || encoding == Some(vnab_core::encoding::Codepage::Utf16Le) {
        return crate::pe::find(bytes, b"p\0r\0o\0f\0").is_some();
    }
    if encoding == Some(vnab_core::encoding::Codepage::Utf16Be) {
        return crate::pe::find(bytes, b"\0p\0r\0o\0f").is_some();
    }
    crate::pe::find(bytes, b"prof").is_some()
}

/// 解析 `.dref` 里的 `psb://<包>/<键>` 引用（前缀不分大小写，兼容 `/` 或 `\`）。
pub(crate) fn parse_psb_ref(line: &str) -> Option<(&str, &str)> {
    let s = line.trim();
    if s.len() < 6 || !s.get(..6)?.eq_ignore_ascii_case("psb://") {
        return None;
    }
    let rest = s.get(6..)?;
    rest.split_once('/').or_else(|| rest.split_once('\\'))
}

/// 一个打开的游戏。
pub struct Game {
    pub root: PathBuf,
    pub work: PathBuf,
    pub archives: Vec<Arc<Archive>>,
    /// 在游戏的 exe、插件里静态找到的过滤器（Hxv4、Cxdec、插件注册的回调）。
    pub found: Vec<Found>,
    /// 定封包的过滤器时试的全部候选（静态找到的、`--filter` 给的、由文件头推出的）。别处打开封包（回封出来的）也用它。
    pub filters: Vec<Found>,
    /// 没恢复出来的密钥、定不了过滤器的封包等。
    pub notes: Vec<String>,
    /// 没有记号的文本的编码：引擎自己的读取编码（[`text::engine_encoding`]；找不到引擎的 exe 时是 None）。
    pub encoding: Option<vnab_core::encoding::Codepage>,
    /// 静态识别到的引擎代际（KiriKiri 2 / KiriKiri Z；未检测到引擎 exe 时为 None）。
    pub variant: Option<text::EngineVariant>,
    /// Hxv4 的名字。
    pub names: Names,
    /// 这次打开时恢复的名字（false：用的是名字缓存，或没有 Hxv4 封包）。
    pub names_recovered: bool,
    /// 基础存储（项目目录）：游戏目录下的 `data` 封包，它的成员在虚拟路径的根下按自己的目录放。None：游戏没有。
    pub base: Option<usize>,
    /// 各封包在引擎里的存储前缀（规范化）：基础存储是空串，别的是 `<相对游戏目录的路径>>`（`bgimage.xp3>`）。
    prefixes: Vec<String>,
    /// 生效的：虚拟路径里的键（存储前缀 + 规范化的成员名）→ (封包, 成员)。
    map: HashMap<String, (usize, usize)>,
    /// 按完整的引擎路径（算自动搜索路径之前；同一个存储里重名的取最后一个）。
    own: HashMap<String, (usize, usize)>,
    /// 只按文件名找的：自动搜索路径的表里生效的那一份（表里没有的，是生效名单里同名的最后一份）。
    leaves: HashMap<String, (usize, usize)>,
    /// 按自动搜索路径替换了别处同名文件的成员 → 它在虚拟路径里的位置（被替换的那一份的路径，`/` 分隔，存储文件夹写成 `xxx.xp3>/`）。
    placed: HashMap<(usize, usize), String>,
    /// 按自动搜索路径被替换掉的成员 → 生效的那一份。
    replaced: HashMap<(usize, usize), (usize, usize)>,
    /// 生效的成员 → 被它跨封包替换掉的成员列表（[`replaced`] 的反向索引）。
    replaced_by_winner: HashMap<(usize, usize), Vec<(usize, usize)>>,
    /// 同封包内重名时被后一项覆盖的较早成员 → 最终生效的那一份。
    intra_shadowed: HashMap<(usize, usize), (usize, usize)>,
    /// 同封包内重名且当前处于自身路径生效的成员集合。
    intra_active_dups: HashSet<(usize, usize)>,
    /// 生效的 update 成员 → 它最早替换的原版成员（含同封包内重名覆盖，供文本 / 脚本差异对比与同原版校验用）。
    base_of: HashMap<(usize, usize), (usize, usize)>,
    /// 经脚本 AST 核实启用的覆盖规则集合（含 `append_replace`、脚本前缀钩子、`imagediffmap` 与跨扩展名图像族）。
    pub override_rules: crate::override_rules::ScriptRules,
    /// 每个参与非原生覆盖（跨扩展名 / 替换表 / 脚本前缀 / 图像映射）成员的脚本依据。
    override_reasons: HashMap<(usize, usize), crate::override_rules::OverrideReason>,
    /// 生效 update 成员与原版内容逐字节一致性的惰性缓存。
    same_as_base_cache: std::sync::Mutex<HashMap<(usize, usize), bool>>,
    /// 启动脚本里挂载的自动搜索路径，按先后（读不出来是空的）。
    pub mounts: Vec<crate::autopath::Mount>,
    /// PSB 解密密钥；显式设置优先，NEKOPARA Vol. 1/2 可由已验证的 XP3 方案自动选择。
    pub psb_key: Option<u32>,
    /// 正常解析失败后才探测；实例内共享候选，不写入用户的显式密钥设置。
    inferred_psb_keys: std::sync::OnceLock<Vec<u32>>,
    motion_catalog: std::sync::Mutex<Option<Arc<crate::motion_catalog::Catalog>>>,
    /// 用户指定的 DataPack（`.dat`）AES-CBC IV（`--datapack-iv` / 设置 `datapack_iv`）。
    pub datapack_iv: Vec<u8>,
    /// KAG 的宏、函数（用到才读；支持取消，取消结果不写入缓存）。
    world: std::sync::Mutex<Option<std::result::Result<Arc<World>, String>>>,
    /// `.dpak` / `.dref` 的引用索引（用到才读）。
    dref_index: std::sync::OnceLock<std::result::Result<DrefIndex, String>>,
    /// 界面布局里一次只显示一层的层组名（`@prof`，用到才读，挂在实例上随重建刷新）。
    exclusive: std::sync::OnceLock<std::result::Result<Arc<HashSet<String>>, String>>,
}

/// 打开游戏时的可选加密覆盖参数（CLI 全局标志与 GUI 引擎设置共用）。
#[derive(Debug, Clone, Default)]
pub struct OpenOptions {
    pub filter: Option<Scheme>,
    pub psb_key: Option<u32>,
    pub datapack_iv: Vec<u8>,
}

impl Game {
    /// `root` 为空时用当前目录。Hxv4 的名字有缓存就用，没有就恢复一遍。
    pub fn open(root: Option<PathBuf>, work: Option<PathBuf>) -> Result<Self> {
        Self::open_full(root, work, true, OpenOptions::default(), &Task::silent())
    }

    /// `recover`：没有名字缓存时恢复名字。
    pub fn open_with(root: Option<PathBuf>, work: Option<PathBuf>, recover: bool) -> Result<Self> {
        Self::open_full(root, work, recover, OpenOptions::default(), &Task::silent())
    }

    /// 带可选过滤器、PSB 密钥与 DataPack IV 打开游戏。
    pub fn open_options(root: Option<PathBuf>, work: Option<PathBuf>, opts: OpenOptions, task: &Task) -> Result<Self> {
        Self::open_full(root, work, true, opts, task)
    }

    /// 带任务打开（界面列出游戏目录时）：找过滤器、读封包索引、恢复 Hxv4 文件名（没有名字缓存时同步完成）均报阶段和进度，能取消。
    /// 返回前已完成文件名恢复与虚拟路径/自动搜索路径装配，不把未恢复的哈希树交回界面。
    pub fn open_task(root: PathBuf, task: &Task) -> Result<Self> {
        Self::open_full(Some(root), None, true, OpenOptions::default(), task)
    }

    /// 控制台、命令行与顶栏显示的引擎代际名（`KiriKiri Z` / `KiriKiri 2` / `KiriKiri`）。
    pub fn variant_name(&self) -> &'static str {
        if self.variant == Some(text::EngineVariant::KrkrZ) || self.archives.iter().any(|a| a.is_hxv4()) {
            "KiriKiri Z"
        } else if self.variant == Some(text::EngineVariant::Krkr2) {
            "KiriKiri 2"
        } else {
            "KiriKiri"
        }
    }

    /// 无法确定加密方案的封包数。
    pub fn unknown_archives(&self) -> usize {
        self.archives.iter().filter(|a| a.scheme.is_none()).count()
    }

    /// 各封包合并后的精炼加密标签：`(顶栏与主行标签, 概览简写, 是否存在异常/警告)`。
    /// 无加密时顶栏标签为 `None`（不画蛇添足），概览简写为 `"无加密"`。
    pub fn encryption_summary(&self) -> (Option<String>, String, bool) {
        let mut names: Vec<&'static str> = Vec::new();
        let mut unknown = 0usize;
        for a in &self.archives {
            match &a.scheme {
                Some(s) => {
                    let n = s.name();
                    if !names.contains(&n) {
                        names.push(n);
                    }
                }
                None => unknown += 1,
            }
        }
        let warn = unknown > 0 || !self.notes.is_empty();
        let plain = Scheme::Plain.name();
        match (names.as_slice(), unknown) {
            ([n], 0) if *n == plain => (None, tr!("无加密", "Unencrypted").to_owned(), warn),
            ([n], 0) => (Some((*n).to_owned()), (*n).to_owned(), warn),
            ([], u) if u > 0 => (Some(tr!("未知", "Unknown").to_owned()), tr!("未知", "Unknown").to_owned(), true),
            _ => (Some(tr!("混合", "Mixed").to_owned()), tr!("混合", "Mixed").to_owned(), warn),
        }
    }

    /// 用当前游戏配置的 `psb_key` 解析 PSB（未指定时走默认解析）。
    pub fn parse_psb(&self, b: &[u8]) -> Result<crate::psb::Psb> {
        crate::psb_keys::parse(b, self.psb_key, || self.inferred_psb_keys.get_or_init(|| crate::psb_keys::discover(&self.archives)).clone())
    }

    /// 人物和 CG 的定义索引，浏览器与图库共享；取消或读错时不缓存半成品。
    pub fn motion_catalog(&self, task: &Task) -> Result<Arc<crate::motion_catalog::Catalog>> {
        task.check()?;
        let mut cached = self.motion_catalog.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(value) = &*cached {
            return Ok(value.clone());
        }
        let value = Arc::new(crate::motion_catalog::Catalog::load(self, task)?);
        task.check()?;
        *cached = Some(value.clone());
        Ok(value)
    }

    /// 浏览、差异比较和文本导出共用同一 PSB 解析规则。
    pub fn script_text(&self, name: &str, bytes: &[u8], read: Option<vnab_core::encoding::Codepage>) -> Result<(String, Option<String>)> {
        if ops::detect_member(name, bytes) == ops::Kind::Psb {
            return Ok((self.parse_psb(bytes)?.to_text(), None));
        }
        ops::to_text_opts(name, bytes, read, self.psb_key, &self.datapack_iv)
    }

    /// 保留原 PSB 的实际加密方式；推导密钥不覆盖用户设置。
    pub fn script_from_text(
        &self, name: &str, old: &[u8], new: &str, read: Option<vnab_core::encoding::Codepage>, write: Option<vnab_core::encoding::Codepage>,
    ) -> Result<Option<Vec<u8>>> {
        let key = if ops::detect_member(name, old) == ops::Kind::Psb { self.parse_psb(old)?.crypt.map(|c| c.key).or(self.psb_key) } else { self.psb_key };
        ops::from_text_opts(name, old, new, read, write, key, &self.datapack_iv)
    }

    fn open_full(root: Option<PathBuf>, work: Option<PathBuf>, recover: bool, opts: OpenOptions, task: &Task) -> Result<Self> {
        let OpenOptions { filter, psb_key, datapack_iv } = opts;
        let root = match root {
            Some(r) => r,
            None => std::env::current_dir()?,
        };
        let work = work.unwrap_or_else(|| root.join("workplace"));
        let paths = archives(&root, &work)?;
        if paths.is_empty() {
            bail!("{}", trf!("{} 里没有 XP3 封包，用 -g 指定游戏目录", "{} has no XP3 archives; use -g", root.display()));
        }
        crate::fsx::protect(&root);
        // 读 exe、插件找过滤器和密钥（静态分析），读引擎的读取编码与代际。
        task.check()?;
        task.stage(tr!("解析加密参数", "Analyzing encryption"), 0);
        let pe_files = keys::candidates(&root);
        let (found, pe_notes) = keys::recover_files(&root, &pe_files);
        let mut notes: Vec<String> = Vec::new();
        let (encoding, variant) = text::engine_profile(&root)?;
        task.check()?;
        // 候选：用户给的 > 静态找到的 > 没有注册过滤器（不过滤）再加上由文件头推出的。都要用 Adler-32 核对、唯一才认。
        let filter_tag = filter.as_ref().map_or_else(String::new, Scheme::detail);
        let hxv4 = found.iter().filter(|f| matches!(f.scheme, Scheme::Hxv4(..))).cloned();
        let fixed: Vec<Found> = found.iter().filter(|f| !matches!(f.scheme, Scheme::Hxv4(..))).cloned().collect();
        let probe = filter.is_none() && fixed.is_empty();
        let mut filters: Vec<Found> = match filter {
            Some(scheme) => vec![Found { scheme, from: "--filter".to_owned() }],
            None if !fixed.is_empty() => fixed,
            None => vec![Found { scheme: Scheme::Plain, from: String::new() }],
        };
        filters.extend(hxv4);
        let mut base_stamp = vnab_core::cache::Stamp::new("krkr-xp3", 4);
        base_stamp.str(&filter_tag);
        base_stamp.str(vnab_core::i18n::lang_code());
        base_stamp.u64(filters.len() as u64);
        for f in &filters {
            base_stamp.str(&f.scheme.detail());
        }
        for exe in &pe_files {
            base_stamp.file(exe);
        }
        use rayon::prelude::*;
        task.stage(tr!("读取封包索引", "Reading archive indexes"), paths.len() as u64);
        let opened: Vec<(Archive, vnab_core::cache::Stamp, bool)> = paths
            .par_iter()
            .map(|p| -> Result<(Archive, vnab_core::cache::Stamp, bool)> {
                task.check()?;
                task.detail(file_name(p));
                let mut stamp = base_stamp.clone();
                stamp.file(p);
                let (arc, hit) = if let Some(cached) = Archive::open_cached(p, &stamp)? {
                    (cached, true)
                } else {
                    // 打不开的封包不能跳过：少了它，虚拟文件系统就是别的样子。
                    (Archive::open(p, &filters)?, false)
                };
                task.advance(1);
                Ok((arc, stamp, hit))
            })
            .collect::<Result<_>>()?;
        task.check()?;
        task.stage(tr!("整理封包信息", "Preparing archive metadata"), 0);
        let mut list: Vec<Archive> = Vec::with_capacity(opened.len());
        let mut stamps: Vec<vnab_core::cache::Stamp> = Vec::with_capacity(opened.len());
        let mut from_cache: Vec<bool> = Vec::with_capacity(opened.len());
        for (arc, stamp, hit) in opened {
            list.push(arc);
            stamps.push(stamp);
            from_cache.push(hit);
        }
        if probe {
            if from_cache.iter().all(|&hit| hit) {
                for a in &list {
                    if let Some(s) = &a.scheme
                        && !filters.iter().any(|f| f.scheme.same(s))
                    {
                        filters.push(Found { scheme: s.clone(), from: a.scheme_from.clone() });
                    }
                }
            } else if list.iter().any(|a| !a.is_hxv4() && a.scheme.is_none()) {
                task.stage(tr!("推导加密参数", "Deriving encryption"), 0);
                let mut derived: Vec<Scheme> = Vec::new();
                for a in list.iter().filter(|a| !a.is_hxv4()) {
                    task.check()?;
                    task.detail(a.name());
                    for s in a.derive().with_context(|| a.name())? {
                        if !derived.iter().any(|d| d.same(&s)) {
                            derived.push(s);
                        }
                    }
                }
                if !derived.is_empty() {
                    let from = tr!("文件头推导", "Header derivation");
                    filters.extend(derived.into_iter().map(|scheme| Found { scheme, from: from.to_owned() }));
                    task.stage(tr!("校验加密参数", "Checking encryption"), list.len() as u64);
                    for (a, hit) in list.iter_mut().zip(&mut from_cache) {
                        task.check()?;
                        task.detail(a.name());
                        a.rechoose(&filters);
                        *hit = false;
                        task.advance(1);
                    }
                }
            }
        }
        // 零Adler补丁的正文加密PSB仍须用同游戏已校验的头密钥完整解析。
        if list.iter().any(Archive::needs_zero_psb_keys) {
            let keys = crate::psb_keys::discover_refs(list.iter().filter(|a| a.scheme.is_some()));
            if !keys.is_empty() {
                for (archive, hit) in list.iter_mut().zip(&mut from_cache) {
                    if archive.needs_zero_psb_keys() {
                        archive.rechoose_zero_psb_keys(&filters, &keys);
                        *hit = false;
                    }
                }
            }
        }
        let uncached = from_cache.iter().filter(|&&hit| !hit).count();
        if uncached > 0 {
            task.check()?;
            task.stage(tr!("保存封包索引缓存", "Caching archive indexes"), uncached as u64);
            list.par_iter().zip(&stamps).zip(&from_cache).for_each(|((a, stamp), hit)| {
                if !hit {
                    a.save_cache(stamp);
                    task.advance(1);
                }
            });
        }
        // 仅在存在无法解密/识别过滤器的封包时才暴露 PE 探测错误（如无加密游戏使用带 BOOTSTRAP 的启动器模板时，缺 PARAMS 属正常现象）。
        if list.iter().any(|a| a.scheme.is_none()) {
            notes.extend(pe_notes);
        }
        for a in &list {
            notes.extend(a.problems.iter().map(|p| format!("{}：{p}", a.name())));
        }
        // 引擎只有一个全局的过滤器（XP3Archive.cpp 的 TVPXP3ArchiveExtractionFilter）：各封包定出来的应当一样。
        let mut chosen: Vec<&Scheme> = Vec::new();
        for s in list.iter().filter(|a| !a.is_hxv4()).filter_map(|a| a.scheme.as_ref()) {
            if !chosen.iter().any(|c| c.same(s)) {
                chosen.push(s);
            }
        }
        if chosen.len() > 1 {
            notes.push(trf!(
                "封包加密方案不一致（{}），请核对或通过 --filter 指定",
                "Archives disagree on encryption ({}); verify or specify with --filter",
                chosen.iter().map(|s| s.detail()).collect::<Vec<_>>().join("；")
            ));
        }
        task.check()?;
        task.stage(tr!("整理名称索引", "Preparing name index"), 0);
        let mut names_recovered = false;
        let names = match hxv4_id(&found).filter(|_| list.iter().any(Archive::is_hxv4)) {
            Some(id) => {
                let names = Names::load_with_domain(&id, &work, hxv4_domain(&found));
                if recover && names.is_empty() {
                    task.check()?;
                    task.stage(tr!("扫描外部文件", "Scanning external files"), 0);
                    let extra = names::Extra::gather(&root, &work, &mut notes);
                    names_recovered = true;
                    names::recover(&list, &names, &id, &extra, task)?.0
                } else {
                    names
                }
            }
            None => Names::default(),
        };
        task.check()?;
        task.stage(tr!("装配虚拟路径", "Building virtual paths"), 0);
        // 跨游戏名字池：仅在本次新恢复了 Hxv4 名字，或存在未命中索引缓存的普通封包时并入，避免热打开同步读写 pool.txt。
        let has_fresh_plain = list.iter().zip(&from_cache).any(|(a, &hit)| !a.is_hxv4() && !hit);
        if names_recovered || has_fresh_plain {
            remember(&list, &names, &mut notes);
        }
        let mut archives: Vec<Arc<Archive>> = list.into_iter().map(Arc::new).collect();
        for a in &mut archives {
            Arc::make_mut(a).rename(&names);
        }
        // 存储（StorageIntf.cpp：封包写作 `封包名>成员`，每个封包是一个独立的存储）：基础存储是项目目录（游戏目录下的 `data`
        // 封包），它的成员按相对路径找；别的封包的成员只能写成 `xxx.xp3>成员`，或经自动搜索路径按文件名找。
        type DupGroups = HashMap<String, Vec<(usize, usize)>>;
        type Storages = (Option<usize>, Vec<String>, HashMap<String, (usize, usize)>, DupGroups);
        let storages = |archives: &[Arc<Archive>]| -> Storages {
            let base = archives.iter().position(|x| x.path.parent() == Some(root.as_path()) && stem(&x.path).eq_ignore_ascii_case("data"));
            let prefixes: Vec<String> = (0..archives.len())
                .map(|a| if Some(a) == base { String::new() } else { format!("{}>", xp3::normal(&rel_slash(&root, &archives[a].path))) })
                .collect();
            let total_entries: usize = archives.iter().map(|a| a.entries.len()).sum();
            let mut own = HashMap::with_capacity(total_entries);
            let mut dup_groups: DupGroups = HashMap::new();
            for (a, arc) in archives.iter().enumerate() {
                for (i, e) in arc.entries.iter().enumerate().filter(|(_, e)| !e.notice) {
                    let key = format!("{}{}", prefixes[a], xp3::normal(&e.name));
                    if let Some(prev) = own.insert(key.clone(), (a, i)) {
                        dup_groups.entry(key).or_insert_with(|| vec![prev]).push((a, i));
                    }
                }
            }
            (base, prefixes, own, dup_groups)
        };
        // 自动搜索路径（启动脚本里挂载的次序，见 `autopath`）：先查缓存，命中时直接重排封包后再建一次存储表。
        task.check()?;
        task.stage(tr!("解析自动搜索路径", "Resolving auto paths"), 0);
        let ap_key = autopath_cache_key(&root, &archives, &names, encoding);
        let analysis_scope = vnab_core::cache::Scope::engine("krkr", vnab_core::cache::kind::ANALYSIS);
        let mut pre_storages: Option<Storages> = None;
        let crate::autopath::AutoPaths { mut mounts, mut superseded } = if let Some(raw) =
            vnab_core::cache::read_bytes(analysis_scope, &ap_key, AUTOPATH_CACHE_MAGIC)
            && let Ok(cached) = rmp_serde::from_slice::<crate::autopath::AutoPaths>(&raw)
        {
            cached
        } else {
            let st = storages(&archives);
            let res = match crate::autopath::read(&archives, &st.2, &root, encoding) {
                Ok(m) => {
                    if let Ok(encoded) = rmp_serde::to_vec(&m) {
                        let _ = vnab_core::cache::write_bytes_for(analysis_scope, &ap_key, AUTOPATH_CACHE_MAGIC, &encoded, &root);
                    }
                    m
                }
                Err(e) => {
                    notes.push(trf!(
                            "无法读取启动脚本中的自动搜索路径（{e:#}）：各封包只作为独立的存储列出，不按文件名替换",
                            "cannot read the auto paths from the startup scripts ({e:#}): each archive is listed as its own storage, nothing is replaced by file name"
                        ));
                    crate::autopath::AutoPaths::default()
                }
            };
            pre_storages = Some(st);
            res
        };
        let mut mounted: Vec<usize> = Vec::new();
        for m in &mounts {
            let a = match *m {
                crate::autopath::Mount::Archive(a) | crate::autopath::Mount::ArchiveDir(a, _) => a,
                crate::autopath::Mount::Dir(_) => continue,
            };
            if !mounted.contains(&a) {
                mounted.push(a);
            }
        }
        let (base, prefixes, own, dup_groups) = if !mounted.is_empty() {
            let order: Vec<usize> = (0..archives.len()).filter(|a| !mounted.contains(a)).chain(mounted.iter().copied()).collect();
            let at = |old: usize| order.iter().position(|&o| o == old).unwrap_or(old);
            for m in &mut mounts {
                match m {
                    crate::autopath::Mount::Archive(a) | crate::autopath::Mount::ArchiveDir(a, _) => *a = at(*a),
                    crate::autopath::Mount::Dir(_) => {}
                }
            }
            for (old, win) in &mut superseded {
                *old = at(*old);
                *win = at(*win);
            }
            archives = order.iter().map(|&o| archives[o].clone()).collect();
            storages(&archives)
        } else {
            pre_storages.unwrap_or_else(|| storages(&archives))
        };
        let folder = |a: usize| if Some(a) == base { String::new() } else { format!("{}>/", rel_slash(&root, &archives[a].path)) };
        // 自动搜索路径的表（静态逆向核实 `TVPGetPlacedPath` RVA 0xEA10 / `TVPRebuildAutoPathTable` RVA 0xE2C0）：
        // 引擎找文件时先查照写的完整路径（直接命中就不查自动搜索路径表），找不到才按文件名查表（后挂上的替换先挂上的）。
        // 因此：同一封包内不同目录的同名独立文件（如基础存储里的 `bg/01.png` 和 `ev/01.png`）按完整路径各自独立存在，
        // 不能互吞删除；只有更高优先级封包覆写低优先级封包时，才将各被覆写封包中实际生效的候选替换为新成员并放到其位置（标 update）。
        let mut map = own.clone();
        let (mut placed, mut replaced, mut base_of) = (HashMap::new(), HashMap::new(), HashMap::new());
        let mut leaves: HashMap<String, (usize, usize)> = HashMap::new();
        for (k, v) in &own {
            let e = leaves.entry(leaf_of(k).to_owned()).or_insert(*v);
            *e = (*e).max(*v);
        }
        let table = crate::autopath::table(&mounts, &archives, base, |a, n| format!("{}{n}", prefixes[a]), &own);
        for (leaf, list) in &table {
            let Some((win_key, win)) = list.last().cloned() else { continue };
            leaves.insert(leaf.clone(), win);
            if list.len() < 2 {
                continue;
            }
            // 所有候选都在同一个封包里（如基础存储的 `bg/01.png` 与 `ev/01.png`）：各自独立保留，不互吞。
            if list.iter().all(|(_, (a, _))| *a == win.0) {
                continue;
            }
            // 跨封包覆盖：每个低优先级封包里只替换最后一条候选（自动搜索路径中该封包实际生效的那一份），
            // 避免误删同一封包内其他子目录中的同名独立文件。
            let mut last_per_arc: HashMap<usize, usize> = HashMap::new();
            for (idx, (_, (a, _))) in list[..list.len() - 1].iter().enumerate() {
                if *a != win.0 {
                    last_per_arc.insert(*a, idx);
                }
            }
            let mut victims: Vec<usize> = last_per_arc.into_values().collect();
            victims.sort_unstable();
            let Some(&first_idx) = victims.first() else { continue };
            let (first, (a0, i0)) = list[first_idx].clone();
            for idx in victims {
                let (k, at) = &list[idx];
                replaced.insert(*at, win);
                map.remove(k);
            }
            map.insert(first, win);
            map.remove(&win_key);
            // 显示名：被替换的那一份的写法（目录的大小写照它），文件名用生效的成员的。
            let old = &archives[a0].entries[i0].name;
            let new_leaf = archives[win.0].entries[win.1].name.rsplit('/').next().unwrap_or_default();
            let dir = old.rsplit_once('/').map_or(String::new(), |(d, _)| format!("{d}/"));
            placed.insert(win, format!("{}{dir}{new_leaf}", folder(a0)));
            base_of.entry(win).or_insert((a0, i0));
        }
        // 脚本驱动的运行期覆盖规则：先分析本游戏实际加载的脚本 AST 与开关，核实后再建立带溯源依据的 update 关系。
        task.check()?;
        task.stage(tr!("分析覆盖关系", "Analyzing overrides"), 0);
        let mut override_reasons: HashMap<(usize, usize), crate::override_rules::OverrideReason> = HashMap::new();
        let override_rules = if !mounts.is_empty() {
            let ovr_key = scripts_cache_key("krkr-override-rules", 1, &root, &archives, &names, encoding, false);
            let rules = if let Some(raw) = vnab_core::cache::read_bytes(analysis_scope, &ovr_key, OVERRIDE_RULES_CACHE_MAGIC)
                && let Ok(cached) = rmp_serde::from_slice::<crate::override_rules::ScriptRules>(&raw)
            {
                cached
            } else {
                let computed = crate::override_rules::analyze(&archives, &map, encoding);
                if let Ok(encoded) = rmp_serde::to_vec(&computed) {
                    let _ = vnab_core::cache::write_bytes_for(analysis_scope, &ovr_key, OVERRIDE_RULES_CACHE_MAGIC, &encoded, &root);
                }
                computed
            };
            let mut ctx = crate::override_rules::ApplyCtx {
                archives: &archives,
                mounts: &mounts,
                base,
                root: &root,
                encoding,
                table: &table,
                map: &mut map,
                leaves: &mut leaves,
                placed: &mut placed,
                replaced: &mut replaced,
                base_of: &mut base_of,
                reasons: &mut override_reasons,
            };
            task.check()?;
            task.stage(tr!("应用覆盖规则", "Applying override rules"), 0);
            crate::override_rules::apply(&rules, &mut ctx)?;
            rules
        } else {
            crate::override_rules::ScriptRules::default()
        };
        // 单最高修订补丁模式下被新修订取代的旧版修订封包（如 `patch@r582/597/663.xp3` 被 `patch@r671.xp3` 取代）：
        // 凡新修订封包已含同文件名成员的，全部记为被生效版本替换并移出虚拟路径，不在虚拟路径里残留旧补丁文件夹。
        for (old_arc, win_arc) in superseded {
            let mut win_leaves: HashMap<String, (usize, usize)> = HashMap::new();
            if let Some(arc) = archives.get(win_arc) {
                for (j, e) in arc.entries.iter().enumerate().filter(|(_, e)| !e.notice) {
                    let n = xp3::normal(&e.name);
                    if !n.contains('/') {
                        let target = replaced.get(&(win_arc, j)).copied().unwrap_or((win_arc, j));
                        win_leaves.insert(n, target);
                    }
                }
            }
            if let Some(arc) = archives.get(old_arc) {
                for (i, e) in arc.entries.iter().enumerate().filter(|(_, e)| !e.notice) {
                    let n = xp3::normal(&e.name);
                    if let Some(&target) = win_leaves.get(&n) {
                        replaced.insert((old_arc, i), target);
                        base_of.entry(target).or_insert((old_arc, i));
                        map.remove(&format!("{}{n}", prefixes[old_arc]));
                    }
                }
            }
        }
        // 预建反向索引与同封包重名索引，使 overridden_base / overrides / override_chain / shadowed 均为 O(1)。
        let mut replaced_by_winner: HashMap<(usize, usize), Vec<(usize, usize)>> = HashMap::with_capacity(replaced.len());
        for (&loser, &winner) in &replaced {
            replaced_by_winner.entry(winner).or_default().push(loser);
        }
        let mut intra_shadowed: HashMap<(usize, usize), (usize, usize)> = HashMap::new();
        let mut intra_active_dups: HashSet<(usize, usize)> = HashSet::new();
        for (k, group) in dup_groups {
            let (Some(&first), Some(&latest)) = (group.first(), group.last()) else { continue };
            let final_win = replaced.get(&latest).copied().unwrap_or(latest);
            for &earlier in &group[..group.len().saturating_sub(1)] {
                intra_shadowed.insert(earlier, final_win);
            }
            if map.get(&k) == Some(&latest) {
                base_of.entry(latest).or_insert(first);
                intra_active_dups.insert(latest);
            }
        }
        task.end_quiet();
        let psb_key = psb_key
            .or_else(|| archives.iter().any(|a| matches!(a.scheme.as_ref(), Some(Scheme::NekoparaVol1 | Scheme::NekoparaVol2))).then_some(NEKOPARA_PSB_KEY));
        Ok(Self {
            root,
            work,
            archives,
            found,
            filters,
            notes,
            encoding,
            variant,
            names,
            names_recovered,
            base,
            prefixes,
            map,
            own,
            leaves,
            placed,
            replaced,
            replaced_by_winner,
            intra_shadowed,
            intra_active_dups,
            base_of,
            override_rules,
            override_reasons,
            same_as_base_cache: std::sync::Mutex::new(HashMap::new()),
            mounts,
            psb_key,
            inferred_psb_keys: std::sync::OnceLock::new(),
            motion_catalog: std::sync::Mutex::new(None),
            datapack_iv,
            world: std::sync::Mutex::new(None),
            dref_index: std::sync::OnceLock::new(),
            exclusive: std::sync::OnceLock::new(),
        })
    }

    fn dref_index(&self) -> Result<&DrefIndex> {
        let made = self.dref_index.get_or_init(|| {
            use rayon::prelude::*;
            let key = dref_cache_key(&self.root, &self.archives, &self.names, self.encoding);
            let scope = vnab_core::cache::Scope::engine("krkr", vnab_core::cache::kind::ANALYSIS);
            if let Some(raw) = vnab_core::cache::read_bytes(scope, &key, DREF_CACHE_MAGIC)
                && let Ok(cached) = rmp_serde::from_slice::<DrefIndex>(&raw)
            {
                return Ok(cached);
            }
            let mut drefs: Vec<(&str, usize, usize)> =
                self.map.iter().filter(|(name, _)| ext_of(name) == "dref").map(|(name, &(a, i))| (name.as_str(), a, i)).collect();
            drefs.sort_unstable_by_key(|(name, _, _)| *name);
            type ParsedDref = (Vec<((String, String), (String, usize))>, Vec<((String, String), DrefHit)>, Vec<(String, DrefHit)>);
            let parse_one = |&(name, a, i): &(&str, usize, usize)| -> std::result::Result<ParsedDref, String> {
                let arc = self.archive(a).map_err(|e| format!("{e:#}"))?;
                let b = arc.read(i).map_err(|e| format!("{name}：{e:#}"))?;
                let t = text::decode(&b, self.encoding).map_err(|e| format!("{name}：{e:#}"))?.text;
                let member = arc.entry(i).map(|e| e.name.clone()).unwrap_or_default();
                let (mut dpak, mut dpak_diff, mut member_diff) = (Vec::new(), Vec::new(), Vec::new());
                for (n, line) in t.trim_start_matches('\u{FEFF}').lines().take(2).enumerate() {
                    let trimmed = line.trim();
                    if trimmed.is_empty() {
                        continue;
                    }
                    if let Some((pack, key)) = parse_psb_ref(trimmed) {
                        let pk = (xp3::normal(leaf_of(pack)), xp3::normal(key));
                        dpak.push((pk.clone(), (member.clone(), n)));
                        if n == 1 {
                            dpak_diff.push((pk, (a, i, member.clone())));
                        }
                    } else if n == 1 {
                        let norm = xp3::normal(leaf_of(trimmed));
                        let stem = norm.rsplit_once('.').map_or(norm.as_str(), |x| x.0).to_owned();
                        member_diff.push((norm, (a, i, member.clone())));
                        if !stem.is_empty() {
                            member_diff.push((stem, (a, i, member.clone())));
                        }
                    }
                }
                Ok((dpak, dpak_diff, member_diff))
            };
            // `OnceLock::get_or_init` 持有不可重入初始化锁：若当前已在 Rayon 池内，顺序解析，
            // 避免 `par_iter` 窃取外层同池任务重入 `get_or_init` 触发自死锁。
            let parsed: Vec<ParsedDref> = if rayon::current_thread_index().is_some() {
                drefs.iter().map(parse_one).collect::<std::result::Result<_, _>>()?
            } else {
                drefs.par_iter().map(parse_one).collect::<std::result::Result<_, _>>()?
            };
            let mut out = DrefIndex::default();
            for (dpak, dpak_diff, member_diff) in parsed {
                for (pk, val) in dpak {
                    out.dpak.entry(pk).or_default().push(val);
                }
                for (pk, hit) in dpak_diff {
                    out.dpak_diff.entry(pk).or_default().push(hit);
                }
                for (k, hit) in member_diff {
                    out.member_diff.entry(k).or_default().push(hit);
                }
            }
            if let Ok(encoded) = rmp_serde::to_vec(&out) {
                let _ = vnab_core::cache::write_bytes_for(scope, &key, DREF_CACHE_MAGIC, &encoded, &self.root);
            }
            Ok(out)
        });
        made.as_ref().map_err(|e| anyhow::anyhow!("{e}"))
    }

    /// `.dpak`（装着图片资源的 PSB）的资源被哪些 `.dref` 引用：(`.dpak` 的文件名, 资源键)（都规范化）→ [(`.dref` 成员名, 第几行：
    /// 0 底图、1 差分)]。`.dpak` 的键是图自己的名字（有的是一串 32 位十六进制，不是名字没恢复：`.dref` 就是这样写的，
    /// `diffimage2.tjs` 照写的键去取），给人看时用引用它的 `.dref` 做标签。读不了的 `.dref` 是错。
    pub fn dpak_refs(&self) -> Result<&DpakRefs> {
        Ok(&self.dref_index()?.dpak)
    }

    /// 将 `(pack_leaf, key)` 作为差分（第 2 行）引用的全部生效 `.dref`：`(封包下标, 成员下标, .dref 成员名)`。
    pub fn dref_for_dpak_diff(&self, pack_leaf: &str, key: &str) -> Result<Vec<(usize, usize, String)>> {
        let pk = (xp3::normal(leaf_of(pack_leaf)), xp3::normal(key));
        Ok(self.dref_index()?.dpak_diff.get(&pk).cloned().unwrap_or_default())
    }

    /// 将普通图片成员作为差分（第 2 行）引用的全部生效 `.dref`：`(封包下标, 成员下标, .dref 成员名)`。
    pub fn dref_for_member_diff(&self, member: &str) -> Result<Vec<(usize, usize, String)>> {
        let idx = self.dref_index()?;
        let norm = xp3::normal(leaf_of(member));
        let mut out = idx.member_diff.get(&norm).cloned().unwrap_or_default();
        if let Some((stem, _)) = norm.rsplit_once('.')
            && let Some(extra) = idx.member_diff.get(stem)
        {
            for item in extra {
                if !out.iter().any(|x| x.0 == item.0 && x.1 == item.1) {
                    out.push(item.clone());
                }
            }
        }
        Ok(out)
    }

    /// 游戏的 KAG 宏、TJS 函数：生效的 `.ks`、`.tjs`（支持任务取消与磁盘缓存）。
    pub fn world_task(&self, task: &Task) -> Result<Arc<World>> {
        task.check()?;
        let mut guard = self.world.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(made) = guard.as_ref() {
            return made.clone().map_err(|e| anyhow::anyhow!("{e}"));
        }
        match self.read_world(task) {
            Ok(w) => {
                let w = Arc::new(w);
                *guard = Some(Ok(w.clone()));
                Ok(w)
            }
            Err(e) if vnab_core::task::is_cancelled(&e) => Err(e),
            Err(e) => {
                let msg = format!("{e:#}");
                *guard = Some(Err(msg.clone()));
                Err(anyhow::anyhow!("{msg}"))
            }
        }
    }

    /// 游戏的 KAG 宏、TJS 函数：生效的 `.ks`、`.tjs`。
    pub fn world(&self) -> Result<Arc<World>> {
        self.world_task(&Task::silent())
    }

    fn read_world(&self, task: &Task) -> Result<World> {
        use rayon::prelude::*;
        task.check()?;
        let key = scripts_cache_key("krkr-world", 1, &self.root, &self.archives, &self.names, self.encoding, true);
        let scope = vnab_core::cache::Scope::engine("krkr", vnab_core::cache::kind::ANALYSIS);
        if let Some(raw) = vnab_core::cache::read_bytes(scope, &key, WORLD_CACHE_MAGIC)
            && let Ok(cached) = World::from_cache_bytes(&raw)
        {
            return Ok(cached);
        }
        let scripts: Vec<(&str, usize, usize, bool)> = self
            .members()
            .into_iter()
            .filter_map(|(name, (a, i))| match ext_of(name).as_str() {
                "ks" => Some((name, a, i, true)),
                "tjs" => Some((name, a, i, false)),
                _ => None,
            })
            .collect();
        for &(name, a, _, _) in &scripts {
            let arc = self.archive(a)?;
            ensure!(arc.scheme.is_some(), "{}", trf!("{} 的过滤器不明，无法读取 {name}", "unknown filter of {}, cannot read {name}", arc.name()));
        }
        let zh = vnab_core::i18n::zh();
        let parse_one = |&(name, a, i, is_ks): &(&str, usize, usize, bool)| -> Result<Option<crate::kag::ParsedMember>> {
            task.check()?;
            vnab_core::i18n::with_zh(zh, || {
                let arc = self.archive(a)?;
                let b = arc.read(i).with_context(|| name.to_owned())?;
                match ops::detect_member(name, &b) {
                    ops::Kind::Tjs2 => Ok(Some(crate::kag::parse_bytecode_member(name, &b, Some(task))?)),
                    ops::Kind::Text => {
                        let text = text::decode(&b, self.encoding).with_context(|| name.to_owned())?.text;
                        Ok(Some(if is_ks { crate::kag::parse_ks_member(name, &text) } else { crate::kag::parse_tjs_member(name, &text) }))
                    }
                    _ => Ok(None),
                }
            })
        };
        let parsed: Vec<Option<crate::kag::ParsedMember>> = if crate::tjs::decompile::on_big_stack() {
            // 已在大栈池内调用时顺序执行，避免持 `self.world` 锁期间重入窃取同池任务。
            scripts.iter().map(parse_one).collect::<Result<_>>()?
        } else {
            crate::tjs::decompile::run_on_big_stack(|| scripts.par_iter().map(parse_one).collect::<Result<_>>())?
        };
        task.check()?;
        let mut w = World::default();
        for item in parsed.into_iter().flatten() {
            w.merge_member(item);
        }
        w.finish()?;
        w.prune_unused_stories();
        if let Ok(encoded) = w.to_cache_bytes() {
            let _ = vnab_core::cache::write_bytes_for(scope, &key, WORLD_CACHE_MAGIC, &encoded, &self.root);
        }
        Ok(w)
    }

    /// 一个封包在工作目录里的键（`archive\unpack\<封包>`、`pic\png\<封包>`……）：[`Game::sub`] 用 `/` 连起来（`data`、`sub/patch2`）。
    pub fn key(&self, a: &Archive) -> String {
        self.sub(a).components().map(|c| c.as_os_str().to_string_lossy().into_owned()).collect::<Vec<_>>().join("/")
    }

    /// 图成员显示用的内容（预览、查看器、拼图）：`pic\new` 里有汉化后的图就用它（查看器以 `--orig` 启动时不用），
    /// 否则是封包里的。
    pub fn picture(&self, a: usize, i: usize) -> Result<Vec<u8>> {
        let arc = self.archive(a)?;
        let safe = crate::cmd::member_rel(&arc.entry(i)?.name)?;
        let bytes = match vnab_core::workplace::localized(&self.work, &self.key(arc), &safe)? {
            Some(b) => b,
            None => arc.read(i)?,
        };
        if !bytes.starts_with(crate::tlgqoi::REF) {
            return Ok(bytes);
        }
        let reference = crate::tlgqoi::reference(&bytes)?;
        let hash = crate::hxv4::file_hash_with(&reference.name, self.names.domain());
        let hashed_in =
            |index: usize| self.archives[index].entries.iter().position(|e| e.bindings.iter().any(|binding| binding.file == hash)).map(|i| (index, i));
        let target = self
            .find(&reference.name)
            .or_else(|| arc.find(&reference.name).map(|i| (a, i)))
            .or_else(|| hashed_in(a))
            .or_else(|| (0..self.archives.len()).filter(|&index| index != a).find_map(|index| self.archives[index].find(&reference.name).map(|i| (index, i))))
            .or_else(|| (0..self.archives.len()).filter(|&index| index != a).find_map(hashed_in))
            .with_context(|| trf!("TLGref 目标 {} 不在游戏封包中", "TLGref target {} is missing from game archives", reference.name))?;
        let target_bytes = self.archive(target.0)?.read(target.1)?;
        ensure!(
            target_bytes.starts_with(crate::tlgqoi::QOI) && target_bytes.get(20..24) == Some(b"QHDR"),
            "{}",
            trf!("TLGref 目标 {} 不是 QHDR 图层容器", "TLGref target {} is not a QHDR layer container", reference.name)
        );
        ensure!(
            crate::io::u32_at(&target_bytes, 32) == Some(reference.layer_count),
            "{}",
            tr!("TLGref 与目标图层数不符", "TLGref layer count differs from target")
        );
        let image = crate::tlgqoi::decode_layer(&target_bytes, reference.layer)?;
        ensure!((image.width, image.height) == (reference.width, reference.height), "{}", tr!("TLGref 与目标尺寸不符", "TLGref dimensions differ from target"));
        crate::images::to_png(&image)
    }

    /// 图成员显示用的开头 `n` 字节：优先读 `pic\new`（`--orig` 时不用），否则流式读封包成员的开头。
    pub fn picture_head(&self, a: usize, i: usize, n: usize) -> Result<Vec<u8>> {
        use std::io::Read as _;
        let arc = self.archive(a)?;
        if !vnab_core::workplace::originals_only() {
            let safe = crate::cmd::member_rel(&arc.entry(i)?.name)?;
            let p = vnab_core::workplace::pic_new(&self.work, &self.key(arc), &safe)?;
            match std::fs::File::open(&p) {
                Ok(f) => {
                    let mut buf = Vec::with_capacity(n.min(4096));
                    f.take(n as u64).read_to_end(&mut buf).with_context(|| trf!("无法读取 {}", "cannot read {}", p.display()))?;
                    return Ok(buf);
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(anyhow::Error::from(e).context(trf!("无法读取 {}", "cannot read {}", p.display()))),
            }
        }
        arc.head(i, n)
    }

    /// 图成员的缓存标记：(只看原图, `pic\new` 文件的修改时间和长度)；用于缓存感知 `pic\new` 改动与 `--orig`。
    pub fn picture_tag(&self, a: usize, i: usize) -> (bool, Option<(u128, u64)>) {
        let orig = vnab_core::workplace::originals_only();
        if orig {
            return (true, None);
        }
        let meta = self
            .archive(a)
            .ok()
            .and_then(|arc| {
                let safe = crate::cmd::member_rel(&arc.entry(i).ok()?.name).ok()?;
                vnab_core::workplace::pic_new(&self.work, &self.key(arc), &safe).ok()
            })
            .and_then(|p| std::fs::metadata(p).ok());
        let stamp = meta.map(|m| {
            let t = m.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| d.as_nanos());
            (t, m.len())
        });
        (false, stamp)
    }

    /// 界面布局里一次只显示一层的层组名（`@prof`，挂在 `Game` 实例上随重建刷新，并行预筛并持久化到本地缓存）。
    pub(crate) fn exclusive_names(&self) -> Result<Arc<HashSet<String>>> {
        let made = self.exclusive.get_or_init(|| {
            use rayon::prelude::*;
            let key = scripts_cache_key("krkr-exclusive", 1, &self.root, &self.archives, &self.names, self.encoding, false);
            let scope = vnab_core::cache::Scope::engine("krkr", vnab_core::cache::kind::ANALYSIS);
            if let Some(raw) = vnab_core::cache::read_bytes(scope, &key, EXCLUSIVE_CACHE_MAGIC)
                && let Ok(cached) = rmp_serde::from_slice::<Vec<String>>(&raw)
            {
                return Ok(Arc::new(cached.into_iter().collect()));
            }
            let ks_list: Vec<(&str, usize, usize)> =
                self.map.iter().filter(|(name, _)| ext_of(name) == "ks").map(|(name, &(a, i))| (name.as_str(), a, i)).collect();
            let zh = vnab_core::i18n::zh();
            let scan_one = |&(name, a, i): &(&str, usize, usize)| -> std::result::Result<Vec<String>, String> {
                vnab_core::i18n::with_zh(zh, || {
                    let arc = self.archive(a).map_err(|e| format!("{e:#}"))?;
                    let bytes = arc.read(i).map_err(|e| format!("{name}: {e:#}"))?;
                    if !may_contain_prof(&bytes, self.encoding) {
                        return Ok(Vec::new());
                    }
                    let t = text::decode(&bytes, self.encoding).map_err(|e| format!("{name}: {e:#}"))?.text;
                    let mut out = Vec::new();
                    for line in t.lines().map(str::trim_start) {
                        let Some(rest) = line.strip_prefix("@prof").or_else(|| line.strip_prefix("[prof")) else { continue };
                        if !rest.starts_with([' ', '\t']) {
                            continue;
                        }
                        if let Some(v) = rest.split_whitespace().find_map(|w| w.strip_prefix("name=")) {
                            out.push(v.trim_matches(['"', '\'', ']']).to_owned());
                        }
                    }
                    Ok(out)
                })
            };
            // `OnceLock::get_or_init` 持有不可重入初始化锁：若当前已在 Rayon 池内，顺序扫描，
            // 避免 `par_iter` 窃取外层同池任务重入 `get_or_init` 触发自死锁。
            let found: Vec<Vec<String>> = if rayon::current_thread_index().is_some() {
                ks_list.iter().map(scan_one).collect::<std::result::Result<_, _>>()?
            } else {
                ks_list.par_iter().map(scan_one).collect::<std::result::Result<_, _>>()?
            };
            let mut names: HashSet<String> = HashSet::new();
            for list in found {
                names.extend(list);
            }
            let mut sorted: Vec<String> = names.iter().cloned().collect();
            sorted.sort();
            if let Ok(encoded) = rmp_serde::to_vec(&sorted) {
                let _ = vnab_core::cache::write_bytes_for(scope, &key, EXCLUSIVE_CACHE_MAGIC, &encoded, &self.root);
            }
            Ok(Arc::new(names))
        });
        made.clone().map_err(|e| anyhow::anyhow!(e))
    }

    pub fn archive(&self, i: usize) -> Result<&Arc<Archive>> {
        self.archives.get(i).context(tr!("封包序号越界", "archive index out of range"))
    }

    /// 封包路径 → 序号。
    pub fn index_of(&self, path: &Path) -> Option<usize> {
        self.archives.iter().position(|a| a.path == path)
    }

    /// 输入里写的封包：空 = 全部；否则是封包名（`scn`、`scn.xp3`，不分大小写）或文件路径。
    pub fn pick(&self, names: &[String]) -> Result<Vec<usize>> {
        if names.is_empty() {
            return Ok((0..self.archives.len()).collect());
        }
        names
            .iter()
            .map(|n| {
                let by_path = self.archives.iter().position(|a| a.path == Path::new(n));
                let same = |s: &str| s.to_lowercase() == n.to_lowercase();
                by_path
                    .or_else(|| self.archives.iter().position(|a| same(&a.name()) || same(&stem(&a.path))))
                    .with_context(|| trf!("游戏里没有封包 {n}", "no archive named {n} in the game"))
            })
            .collect()
    }

    /// 相对游戏目录的路径。
    pub fn rel(&self, p: &Path) -> String {
        p.strip_prefix(&self.root).unwrap_or(p).display().to_string()
    }

    /// 一个封包在工作目录里的子目录：相对路径去掉扩展名（不同子目录里可以有同名的封包）。
    pub fn sub(&self, a: &Archive) -> PathBuf {
        a.path.strip_prefix(&self.root).map_or_else(|_| PathBuf::from(stem(&a.path)), |p| p.with_extension(""))
    }

    /// 生效的全部成员（按虚拟路径里的键排序：基础存储的成员是规范化的成员名，别的存储的带前缀 `xxx.xp3>`）。
    pub fn members(&self) -> BTreeMap<&str, (usize, usize)> {
        self.map.iter().map(|(n, v)| (n.as_str(), *v)).collect()
    }

    /// 生效的全部成员位置（无序直接迭代，避免构造中间 `BTreeMap`）。
    pub(crate) fn member_locs(&self) -> impl Iterator<Item = (usize, usize)> + '_ {
        self.map.values().copied()
    }

    /// 按名字找生效的成员（`TVPGetPlacedPath`）：先照写的样子（虚拟路径里的键，再是完整的引擎路径 `xxx.xp3>成员`），
    /// 再只看文件名（自动搜索路径的表）。
    pub fn find(&self, name: &str) -> Option<(usize, usize)> {
        let n = xp3::normal(name);
        self.map.get(&n).or_else(|| self.own.get(&n)).or_else(|| self.leaves.get(leaf_of(&n))).copied()
    }

    /// 成员在引擎里的完整路径（规范化）：存储前缀 + 成员名。
    pub fn engine_path(&self, a: usize, i: usize) -> Option<String> {
        let e = self.archives.get(a)?.entries.get(i)?;
        Some(format!("{}{}", self.prefixes.get(a)?, xp3::normal(&e.name)))
    }

    /// 封包在虚拟路径里的文件夹（存储名，引擎的写法 `bgimage.xp3>`）；基础存储是 None（成员直接在根下）。
    /// 封包在自动搜索路径里是第几项（从 1 起）；没挂上的是 None。
    pub fn mounted_at(&self, a: usize) -> Option<usize> {
        self.mounts.iter().position(|m| matches!(m, crate::autopath::Mount::Archive(x) | crate::autopath::Mount::ArchiveDir(x, _) if *x == a)).map(|p| p + 1)
    }

    /// 成员 `(a, i)` 在自动搜索路径里的最高生效优先级（1 起，越大越晚挂载、优先级越高；未挂载或基础存储根为 0）。
    #[must_use]
    pub fn mount_rank(&self, a: usize, i: usize) -> usize {
        let Some(e) = self.archives.get(a).and_then(|arc| arc.entries.get(i)) else {
            return 0;
        };
        let norm = xp3::normal(&e.name);
        let dir = norm.rsplit_once('/').map_or(String::new(), |(d, _)| format!("{d}/"));
        let mut best = 0usize;
        for (idx, m) in self.mounts.iter().enumerate() {
            let hit = match m {
                crate::autopath::Mount::Dir(d) => Some(a) == self.base && dir == *d,
                crate::autopath::Mount::Archive(x) => *x == a && dir.is_empty(),
                crate::autopath::Mount::ArchiveDir(x, sub) => *x == a && dir == *sub,
            };
            if hit {
                best = idx + 1;
            }
        }
        best
    }

    /// 成员在资源浏览器虚拟路径视图中的展示路径（`/` 分隔）：
    /// 所有封包（含 `data.xp3`）一律保持封包层级 `<相对封包路径>/<成员路径>`（不拆平 `data.xp3`、不加 `>` 后缀）；
    /// 经自动搜索路径覆盖其他封包同名成员的，展示在被替换原封包的对应位置（标 `update`）。
    pub fn vfs_display_path(&self, a: usize, i: usize) -> Option<String> {
        let arc_rel = |k: usize| rel_slash(&self.root, &self.archives[k].path);
        if self.placed.contains_key(&(a, i))
            && let Some(&(a0, i0)) = self.base_of.get(&(a, i))
            && let (Some(orig), Some(cur)) = (self.archives.get(a0).and_then(|x| x.entries.get(i0)), self.archives.get(a).and_then(|x| x.entries.get(i)))
        {
            let new_leaf = cur.name.rsplit('/').next().unwrap_or(&cur.name);
            let dir = orig.name.rsplit_once('/').map_or("", |(d, _)| d);
            return Some(if dir.is_empty() { format!("{}/{new_leaf}", arc_rel(a0)) } else { format!("{}/{dir}/{new_leaf}", arc_rel(a0)) });
        }
        let e = self.archives.get(a)?.entries.get(i)?;
        Some(format!("{}/{}", arc_rel(a), e.name))
    }

    /// 若虚拟路径目录 `dir` 对应某个封包或封包内子目录，返回 `(封包下标, 封包内子目录相对路径)`（封包根为空串）。
    pub fn vfs_archive_of<'a>(&self, dir: &'a str) -> Option<(usize, &'a str)> {
        for (a, arc) in self.archives.iter().enumerate() {
            let rel = rel_slash(&self.root, &arc.path);
            if dir.eq_ignore_ascii_case(&rel) {
                return Some((a, ""));
            }
            if dir.len() > rel.len() && dir.as_bytes().get(rel.len()) == Some(&b'/') && dir.get(..rel.len()).is_some_and(|head| head.eq_ignore_ascii_case(&rel))
            {
                return Some((a, &dir[rel.len() + 1..]));
            }
        }
        None
    }

    /// 生效的成员替换了哪些封包里的同名成员（按自动搜索路径的文件名；同一个存储里重名的，是前面的那一份所在的封包）。
    #[cfg(test)]
    pub fn overrides(&self, a: usize, i: usize) -> Vec<String> {
        let mut hit: Vec<usize> = self.replaced_by_winner.get(&(a, i)).map(|v| v.iter().map(|l| l.0).collect()).unwrap_or_default();
        if self.intra_active_dups.contains(&(a, i)) {
            hit.push(a);
        }
        hit.sort_unstable();
        hit.dedup();
        hit.into_iter().filter_map(|k| self.archives.get(k)).map(|x| self.shown(&x.path)).collect()
    }

    /// 生效的成员映射引用（供模块内部读取配置表等直接复用）。
    pub(crate) fn active_map(&self) -> &HashMap<String, (usize, usize)> {
        &self.map
    }

    /// 成员参与跨扩展名 / 脚本替换表 / 前缀钩子 / 图像映射覆盖时的脚本依据；原生同名覆盖或未覆盖返回 None。
    pub fn override_reason(&self, a: usize, i: usize) -> Option<&crate::override_rules::OverrideReason> {
        self.override_reasons.get(&(a, i))
    }

    /// 生效的 update 成员所替换的最早（原版）同名成员：(封包下标, 成员下标, 显示来源名)。没有替换的是 None。
    pub fn overridden_base(&self, a: usize, i: usize) -> Option<(usize, usize, String)> {
        let &(oa, oi) = self.base_of.get(&(a, i))?;
        let arc = self.archives.get(oa)?;
        Some((oa, oi, self.shown(&arc.path)))
    }

    /// 生效的 update 成员与被它替换的原版成员内容是否逐字节一致（结果缓存在实例上）。非 update 成员返回 None。
    pub fn update_same_as_base(&self, a: usize, i: usize) -> Option<bool> {
        let (oa, oi, _) = self.overridden_base(a, i)?;
        if let Some(&cached) = self.same_as_base_cache.lock().unwrap_or_else(std::sync::PoisonError::into_inner).get(&(a, i)) {
            return Some(cached);
        }
        let e1 = self.archives.get(a)?.entries.get(i)?;
        let e2 = self.archives.get(oa)?.entries.get(oi)?;
        let same = if e1.size != e2.size || (e1.adler != 0 && e2.adler != 0 && e1.adler != e2.adler) {
            false
        } else {
            match (self.archives[a].read(i), self.archives[oa].read(oi)) {
                (Ok(b1), Ok(b2)) => b1 == b2,
                _ => false,
            }
        };
        self.same_as_base_cache.lock().unwrap_or_else(std::sync::PoisonError::into_inner).insert((a, i), same);
        Some(same)
    }

    /// 批量并行预热多个 update 成员与原版的逐字节一致性缓存（供虚拟路径列出含大量 update 的目录时并发比对）。
    pub(crate) fn warm_update_same_as_base(&self, pairs: &[(usize, usize)]) {
        use rayon::prelude::*;
        if pairs.is_empty() {
            return;
        }
        let mut need_read: Vec<((usize, usize), (usize, usize))> = Vec::new();
        let mut fast_false: Vec<(usize, usize)> = Vec::new();
        {
            let cache = self.same_as_base_cache.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            for &(a, i) in pairs {
                if cache.contains_key(&(a, i)) {
                    continue;
                }
                let Some(&(oa, oi)) = self.base_of.get(&(a, i)) else { continue };
                let (Some(e1), Some(e2)) = (self.archives.get(a).and_then(|x| x.entries.get(i)), self.archives.get(oa).and_then(|x| x.entries.get(oi))) else {
                    continue;
                };
                if e1.size != e2.size || (e1.adler != 0 && e2.adler != 0 && e1.adler != e2.adler) {
                    fast_false.push((a, i));
                } else {
                    need_read.push(((a, i), (oa, oi)));
                }
            }
        }
        let computed: Vec<((usize, usize), bool)> = if need_read.len() <= 1 {
            need_read
                .into_iter()
                .map(|((a, i), (oa, oi))| {
                    let same = match (self.archives[a].read(i), self.archives[oa].read(oi)) {
                        (Ok(b1), Ok(b2)) => b1 == b2,
                        _ => false,
                    };
                    ((a, i), same)
                })
                .collect()
        } else {
            need_read
                .par_iter()
                .map(|&((a, i), (oa, oi))| {
                    let same = match (self.archives[a].read(i), self.archives[oa].read(oi)) {
                        (Ok(b1), Ok(b2)) => b1 == b2,
                        _ => false,
                    };
                    ((a, i), same)
                })
                .collect()
        };
        if !fast_false.is_empty() || !computed.is_empty() {
            let mut cache = self.same_as_base_cache.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            for k in fast_false {
                cache.insert(k, false);
            }
            for (k, same) in computed {
                cache.insert(k, same);
            }
        }
    }

    /// 成员参与的覆盖链（按“原版 → 中间补丁 → 当前生效”先后排列）：返回 `(链中封包列表, 当前项在链中的下标)`。
    /// 没有被替换也未替换其他封包时返回 None。
    pub fn override_chain(&self, a: usize, i: usize) -> Option<(Vec<String>, usize)> {
        // 找到该链最终生效的胜出者 `(wa, wi)`。
        let win = self.replaced.get(&(a, i)).or_else(|| self.intra_shadowed.get(&(a, i))).copied().unwrap_or((a, i));
        let mut losers: Vec<usize> = self.replaced_by_winner.get(&win).map(|v| v.iter().map(|l| l.0).collect()).unwrap_or_default();
        if losers.is_empty() {
            // 同封包内重名覆盖。
            if self.intra_active_dups.contains(&win) {
                let name = self.shown(&self.archives[win.0].path);
                let cur = usize::from((a, i) == win);
                return Some((vec![name.clone(), name], cur));
            }
            return None;
        }
        losers.sort_unstable();
        losers.dedup();
        let base_arc = self.base_of.get(&win).map(|x| x.0);
        // 排先后：基础/原版封包最前，其后按自动搜索路径挂载顺序与封包列表序号排列，最后是生效封包。
        let rank = |arc_idx: usize| -> (u8, usize, usize) {
            let is_base = Some(arc_idx) == base_arc || Some(arc_idx) == self.base;
            let mount_ord = self.mounted_at(arc_idx).unwrap_or(0);
            if is_base && mount_ord == 0 {
                (0, 0, arc_idx)
            } else if is_base {
                (0, mount_ord, arc_idx)
            } else {
                (1, mount_ord, arc_idx)
            }
        };
        losers.sort_by_key(|&x| rank(x));
        let mut chain_idx: Vec<usize> = losers.into_iter().filter(|&x| x != win.0).collect();
        chain_idx.push(win.0);
        if chain_idx.len() < 2 {
            return None;
        }
        let cur = chain_idx.iter().position(|&x| x == a).unwrap_or(chain_idx.len() - 1);
        let names = chain_idx.into_iter().filter_map(|x| self.archives.get(x)).map(|x| self.shown(&x.path)).collect();
        Some((names, cur))
    }

    /// 按自动搜索路径替换了别处同名文件的成员在虚拟路径里的位置（被替换的那一份的路径）；没有替换的是 None。
    pub fn placed(&self, a: usize, i: usize) -> Option<&str> {
        self.placed.get(&(a, i)).map(String::as_str)
    }

    /// 按自动搜索路径被替换掉的成员：生效的那一份的引擎路径（`patch.xp3>a.scn`）；没被替换的是 None。
    pub fn replaced_by(&self, a: usize, i: usize) -> Option<String> {
        let &(k, j) = self.replaced.get(&(a, i))?;
        self.engine_path(k, j)
    }

    /// 一个成员有没有 update（引擎用的是别的成员）。
    pub fn shadowed(&self, a: usize, i: usize) -> bool {
        self.replaced.contains_key(&(a, i)) || self.intra_shadowed.contains_key(&(a, i))
    }

    /// 成员的 update：引擎实际用的那一份所在的封包（相对游戏目录）；没有 update 的是 None。
    /// 按自动搜索路径被替换的，是生效的那一份；同一个存储里重名的，是后面的那一份。
    pub fn update(&self, a: usize, i: usize) -> Option<String> {
        let (k, _) = self.replaced.get(&(a, i)).or_else(|| self.intra_shadowed.get(&(a, i))).copied()?;
        self.archives.get(k).map(|x| self.shown(&x.path))
    }

    /// 相对游戏目录的路径，用 `/` 分隔（控制台里写的样子）。
    pub fn shown(&self, p: &Path) -> String {
        vnab_core::log::path(p, &[&self.root])
    }

    /// 控制台里写路径时相对的目录：工作目录、游戏目录。
    pub fn bases(&self) -> [&Path; 2] {
        [&self.work, &self.root]
    }
}

/// 一个游戏的 Hxv4 密钥的标识（名字缓存用）。
pub fn hxv4_id(found: &[Found]) -> Option<String> {
    found.iter().find_map(|f| match &f.scheme {
        Scheme::Hxv4(k, _) => Some(crate::io::hex(k.index.get(..8).unwrap_or_default())),
        _ => None,
    })
}

/// 一个游戏的 Hxv4 媒体名后缀（名字哈希用，默认 [`crate::hxv4::DOMAIN`]）。
pub fn hxv4_domain(found: &[Found]) -> &str {
    found
        .iter()
        .find_map(|f| match &f.scheme {
            Scheme::Hxv4(k, _) => Some(k.domain.as_str()),
            _ => None,
        })
        .unwrap_or(crate::hxv4::DOMAIN)
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use crate::xp3::tests::create;

    #[test]
    fn nekopara_vol1_opens_emote_psb_layouts() {
        let Ok(root) = std::env::var("NEKOPARA_VOL1_GAME") else { return };
        let work = crate::samples::TempDir::new("nekopara-psb");
        let game = Game::open_full(Some(root.into()), Some(work.0.clone()), false, OpenOptions::default(), &Task::silent()).unwrap();
        let cache = crate::compose::Cache::default();
        assert_eq!(game.psb_key, Some(NEKOPARA_PSB_KEY));
        for (archive_name, prefix) in [
            ("emote.xp3", "アズキ/e-mote3.0アズキ私服a.psb"),
            ("emotewin.xp3", "アズキ/dx_e-mote3.0アズキ私服a.psb"),
            ("emotewin_low.xp3", "アズキ/dxlow_e-mote3.0アズキ私服a_test.psb"),
            ("emotewin.xp3", "バニラ/dx_e-mote3.0バニラ私服a_鈴あり.psb"),
        ] {
            let archive_index = game.archives.iter().position(|a| a.name() == archive_name).unwrap();
            let archive = &game.archives[archive_index];
            let index = archive.entries.iter().position(|e| e.name == prefix).unwrap();
            // 与静态预览使用同一密钥；动作查看器和分层图实际经此缓存读取。
            let psb = cache.psb(&game, archive_index, index).unwrap();
            let model = crate::emote::Model::open(&psb).unwrap();
            let refs: Vec<_> = model
                .objects
                .values()
                .flat_map(|motions| motions.values())
                .flat_map(|motion| &motion.layers)
                .flat_map(|layer| &layer.frames)
                .filter(|frame| frame.mask & 0x80000 != 0)
                .collect();
            assert_eq!(refs.len(), 22, "{archive_name}");
            assert!(refs.iter().all(|frame| matches!(&frame.source, crate::emote::Source::Motion(..))), "{archive_name}");
            assert!(crate::emote::inspect(&model).warnings.iter().all(|warning| !warning.contains("0x80000")), "{archive_name}");
            let icon = model.icons.first().unwrap();
            let image = icon.decode(&psb).unwrap();
            assert!(image.width > 0 && image.height > 0, "{archive_name}");
        }
    }

    #[test]
    fn nekopara_vol2_automatically_decrypts_emote_psb() {
        let Ok(root) = std::env::var("NEKOPARA_VOL2_GAME") else { return };
        let work = crate::samples::TempDir::new("nekopara-vol2-psb");
        let game = Game::open_full(Some(root.into()), Some(work.0.clone()), false, OpenOptions::default(), &Task::silent()).unwrap();
        assert_eq!(game.psb_key, Some(NEKOPARA_PSB_KEY));
        for (archive_name, member) in [
            ("emote.xp3", "アズキ/e-mote3.0アズキ制服a.psb"),
            ("emotewin.xp3", "アズキ/dx_e-mote3.0アズキ制服a.psb"),
            ("emotewin_low.xp3", "アズキ/dxlow_e-mote3.0アズキ制服a.psb"),
        ] {
            let archive = game.archives.iter().find(|a| a.name() == archive_name).unwrap();
            let index = archive.find(member).unwrap();
            let psb = game.parse_psb(&archive.read(index).unwrap()).unwrap();
            assert!(psb.crypt.is_some_and(|crypt| crypt.body), "{archive_name}/{member}");
            assert!(!psb.resources.is_empty(), "{archive_name}/{member}");
        }
    }

    /// 带 oFFs 的 PNG。
    fn png_at(w: u32, h: u32, rgba: [u8; 4], at: Option<(i32, i32)>) -> Vec<u8> {
        let image = crate::images::Image { width: w, height: h, rgba: rgba.repeat((w * h) as usize) };
        let mut b = crate::images::to_png(&image).unwrap();
        if let Some((x, y)) = at {
            let mut body = b"oFFs".to_vec();
            body.extend(x.to_be_bytes());
            body.extend(y.to_be_bytes());
            body.push(0);
            let mut crc = flate2::Crc::new();
            crc.update(&body);
            let mut chunk = 9u32.to_be_bytes().to_vec();
            chunk.extend(&body);
            chunk.extend(crc.sum().to_be_bytes());
            b.splice(33..33, chunk);
        }
        b
    }

    /// 一个 PSB：根字典和资源。
    fn psb(mut root: Vec<(String, crate::psb::Value)>, images: Vec<(&str, Vec<u8>)>) -> Vec<u8> {
        use crate::psb::{Psb, Value};
        for (i, (name, _)) in images.iter().enumerate() {
            root.push(((*name).to_owned(), Value::Res(i as u32)));
        }
        let mut p = Psb::new(2, Value::Dict(root));
        p.resources = images.into_iter().map(|x| x.1).collect();
        p.build().unwrap()
    }

    /// 一张立绘：身体两种、表情两种（在组里）。
    fn pimg() -> Vec<u8> {
        use crate::psb::Value;
        let layer = |id: i64, name: &str, kind: i64, visible: i64, group: Option<i64>| {
            let mut d: Vec<(String, Value)> = [
                ("layer_id", id),
                ("layer_type", kind),
                ("visible", visible),
                ("left", 0),
                ("top", 0),
                ("width", 2),
                ("height", 2),
                ("opacity", 255),
                ("type", 13),
            ]
            .iter()
            .map(|(k, v)| ((*k).to_owned(), Value::int(*v)))
            .collect();
            d.push(("name".into(), Value::str(name)));
            d.extend(group.map(|g| ("group_layer_id".to_owned(), Value::int(g))));
            Value::Dict(d)
        };
        let layers = vec![
            layer(9, "表情", 2, 1, None),
            layer(1, "笑", 0, 1, Some(9)),
            layer(2, "怒", 0, 0, Some(9)),
            layer(3, "制服", 0, 1, None),
            layer(4, "裸", 0, 0, None),
        ];
        let root = vec![("width".into(), Value::int(2)), ("height".into(), Value::int(2)), ("layers".into(), Value::List(layers))];
        let pic = |v: u8| png_at(2, 2, [v, v, v, 255], None);
        psb(root, vec![("1.tlg", pic(1)), ("2.tlg", pic(2)), ("3.tlg", pic(3)), ("4.tlg", pic(4))])
    }

    /// 一个小游戏：剧本、图片、声音、各种拼起来的图，和一个补丁。
    pub fn make(tag: &str) -> crate::samples::TempDir {
        let t = crate::samples::TempDir::new(tag);
        let utf16 = |s: &str| [b"\xFF\xFE".to_vec(), crate::io::utf16_bytes(s)].concat();
        let ks = utf16("*start\r\n@nm t=\"綾\"\r\n「おはよう[r]ございます」[np]\r\n地の文です[np]\r\n");
        let macros =
            utf16("@macro name=nm\r\n@current layer=message1\r\n@ch text=%t\r\n@current layer=message0\r\n@endmacro\r\n@macro name=np\r\n@p\r\n@endmacro\r\n");
        let (room, body, face) = (png_at(2, 2, [9, 8, 7, 255], None), png_at(3, 3, [1, 2, 3, 255], None), png_at(1, 1, [4, 5, 6, 255], None));
        let pack = psb(Vec::new(), vec![("a.png", png_at(2, 2, [10, 20, 30, 255], None)), ("b.png", png_at(1, 2, [200, 0, 0, 255], Some((1, 0))))]);
        let mut wav = b"RIFF\x2C\0\0\0WAVEfmt \x10\0\0\0\x01\0\x01\0\x44\xAC\0\0\x88\x58\x01\0\x02\0\x10\0data\x08\0\0\0".to_vec();
        wav.extend([0u8; 8]);
        let (pimg, dref) = (pimg(), utf16("psb://ev01.dpak/a.png\r\npsb://ev01.dpak/b.png\r\n"));
        let sinfo = utf16("dress\t制服\tdiff\t基本\t制服\r\ndress\t裸\tdiff\t基本\t裸\r\nface\t笑\t表情/笑\r\nface\t怒\t表情/怒\r\n");
        let pos = utf16("[\r\n string \"st01a\",\r\n int 1,\r\n int 1\r\n]");
        let files: [(&str, &[u8], bool); 15] = [
            ("scenario/a.ks", &ks, true),
            ("system/macro.ks", &macros, true),
            ("bgimage/room.png", &room, false),
            ("bgm/m01.wav", &wav, false),
            ("evimage/ev01.dref", &dref, true),
            ("evimage/ev01.dpak", &pack, true),
            ("fgimage/ch_a.pimg", &pimg, true),
            ("fgimage/ch_a.sinfo", &sinfo, true),
            ("fgimage/ch_a.stand", "[%[\"filename\"=>\"ch_a\"]]".as_bytes(), true),
            ("fgimage/st01a.png", &body, false),
            ("fgimage/st01b.png", &face, false),
            ("fgimage/st01b.pos", &pos, true),
            ("main/charlist.csv", "#名,文件\r\n花子,ch_a.stand,,\r\n".as_bytes(), true),
            ("image/btn.png", &room, false),
            ("old.txt", b"old text in the first archive, long enough to be a probe of the filter of it.", true),
        ];
        create(&files, &Scheme::Byte { shift: 3 }, &t.0.join("data.xp3"));
        let new = b"new text in the patch, long enough to be a probe of the filter of it, really.....";
        create(&[("old.txt", new, true), ("ev02.png", &png_at(2, 2, [1, 1, 1, 255], None), false)], &Scheme::Plain, &t.0.join("patch.xp3"));
        t
    }

    /// 没有启动脚本（读不出自动搜索路径）时：基础存储（`data`）的成员按自己的路径，别的封包各是一个存储（`xxx.xp3>`），
    /// 完整路径相同也不互相替换；同一个封包里重名的，后面的是前面的 update。
    #[test]
    fn archives_are_ordered_and_storages_are_separate() {
        let t = crate::samples::TempDir::new("game");
        let d = &t.0;
        let probe = "a longer text so that it can be used to choose the filter of the archive ......".as_bytes();
        for (name, tag) in [("patch10.xp3", "p10"), ("data.xp3", "data"), ("patch2.xp3", "p2"), ("arc/bg.bin", "bg")] {
            create(&[("x.txt", tag.as_bytes(), false), (&format!("{tag}.txt"), probe, true)], &Scheme::Plain, &d.join(name));
        }
        std::fs::write(d.join("note.xp3"), b"not").unwrap();
        let g = Game::open(Some(d.clone()), None).unwrap();
        assert_eq!(g.archives.iter().map(|a| a.name()).collect::<Vec<_>>(), ["data.xp3", "bg.bin", "patch2.xp3", "patch10.xp3"]);
        assert_eq!(g.base, Some(0));
        let (a, i) = g.find("X.TXT").unwrap();
        assert_eq!(g.archives[a].read(i).unwrap(), b"data");
        let (a, i) = g.find("patch10.xp3>x.txt").unwrap();
        assert_eq!(g.archives[a].read(i).unwrap(), b"p10");
        assert!(!g.shadowed(0, 0) && !g.shadowed(a, i));
        assert_eq!(g.vfs_display_path(1, 0).as_deref(), Some("arc/bg.bin/x.txt"));
        assert_eq!(g.vfs_display_path(3, 0).as_deref(), Some("patch10.xp3/x.txt"));
        assert!(g.members().contains_key("arc/bg.bin>x.txt"));
        assert_eq!(g.sub(&g.archives[1]), Path::new("arc").join("bg"));
        assert_eq!(g.pick(&["BG".into(), "patch2.xp3".into()]).unwrap(), [1, 2]);
        assert!(g.pick(&["no".into()]).is_err());
        assert!(Game::open(Some(d.join("none")), None).is_err());
        // 同一个封包里重名的。
        let t2 = crate::samples::TempDir::new("dup");
        create(&[("y.txt", b"1", false), ("y.txt", b"2", false), ("p.txt", probe, true)], &Scheme::Plain, &t2.0.join("data.xp3"));
        let g = Game::open(Some(t2.0.clone()), None).unwrap();
        assert_eq!(g.update(0, 0).as_deref(), Some("data.xp3"));
        assert_eq!(g.overrides(0, 1), ["data.xp3"]);
    }

    /// 自动搜索路径：启动脚本挂上 `scn/`（基础存储里的目录）、背景封包和补丁封包。
    /// - 背景封包是独立的存储：成员在 `bg.xp3>/` 下，不摊到根；
    /// - 补丁封包根目录的同名文件替换 `scn/` 里的那一份：列在 `scn/` 下、标 update，补丁的文件夹里没有它；没有替换对象的留在补丁的文件夹里；
    /// - 背景封包和补丁封包都有的同名文件：后挂上的（补丁）生效，列在先挂上的位置（`bg.xp3>/`），背景封包里的那一份标“被替换”。
    #[test]
    fn auto_paths_replace_by_file_name() {
        let t = crate::samples::TempDir::new("autopath");
        let d = &t.0;
        let probe = "a longer text so that it can be used to choose the filter of the archive ......".as_bytes();
        let startup = "function mount(name) { var a = System.exePath + name; if(Storages.isExistentStorage(a)) Storages.addAutoPath(a + \">\"); }\r\n\
                       Storages.addAutoPath(\"scn/\");\r\nmount(\"bg.xp3\");\r\nmount(\"aaa.xp3\");\r\n";
        create(&[("startup.tjs", startup.as_bytes(), false), ("scn/A.txt.scn", b"old", false), ("d.txt", probe, true)], &Scheme::Plain, &d.join("data.xp3"));
        create(&[("bg1.png", b"b1", false), ("bg2.png", b"b2", false), ("sub/x.png", b"x", false), ("b.txt", probe, true)], &Scheme::Plain, &d.join("bg.xp3"));
        create(
            &[("a.txt.scn", b"new", false), ("extra.txt", b"x", false), ("BG2.png", b"p2", false), ("p.txt", probe, true)],
            &Scheme::Plain,
            &d.join("aaa.xp3"),
        );
        create(&[("z.txt", probe, true)], &Scheme::Plain, &d.join("zz.xp3"));
        let g = Game::open(Some(d.clone()), None).unwrap();
        assert_eq!(g.archives.iter().map(|a| a.name()).collect::<Vec<_>>(), ["data.xp3", "zz.xp3", "bg.xp3", "aaa.xp3"], "{:?}", g.notes);
        use crate::autopath::Mount;
        assert_eq!(g.mounts, [Mount::Dir("scn/".into()), Mount::Archive(2), Mount::Archive(3)]);
        let members = g.members();
        let &(a, i) = members.get("scn/a.txt.scn").unwrap();
        assert_eq!(g.archives[a].read(i).unwrap(), b"new");
        assert_eq!(g.placed(a, i), Some("scn/a.txt.scn"));
        assert!(!members.contains_key("aaa.xp3>a.txt.scn") && members.contains_key("aaa.xp3>extra.txt") && !members.contains_key("extra.txt"));
        let old = g.archives[0].entries.iter().position(|e| e.name == "scn/A.txt.scn").unwrap();
        assert_eq!(g.update(0, old).as_deref(), Some("aaa.xp3"));
        assert_eq!(g.replaced_by(0, old).as_deref(), Some("aaa.xp3>a.txt.scn"));
        assert_eq!(g.overrides(a, i), ["data.xp3"]);
        // 同名的优先级：补丁里的 BG2.png 生效，列在 bg.xp3> 下；bg.xp3 里的那一份被替换。
        let &(pa, pi) = members.get("bg.xp3>bg2.png").unwrap();
        assert_eq!(g.archives[pa].read(pi).unwrap(), b"p2");
        assert_eq!(g.placed(pa, pi), Some("bg.xp3>/BG2.png"));
        assert_eq!(g.update(2, 1).as_deref(), Some("aaa.xp3"));
        assert_eq!(g.overrides(pa, pi), ["bg.xp3"]);
        // 按文件名找：自动搜索路径的表里生效的那一份；照写的完整路径找的是那个存储里的。
        assert_eq!(g.find("bg2.png"), Some((pa, pi)));
        assert_eq!(g.find("bg1.png"), Some((2, 0)));
        assert_eq!(g.find("a.txt.scn"), Some((a, i)));
        // 虚拟路径：每个含生效成员的封包都保持为封包图标（不拆平 data.xp3，不加 `>` 后缀与独立存储标签）。
        let g = Arc::new(g);
        let names = |dir: &str| crate::browse::tree::vfs_items(&g, dir, &[]).into_iter().map(|it| it.name).collect::<Vec<_>>();
        assert_eq!(names(""), ["aaa.xp3", "bg.xp3", "data.xp3", "zz.xp3"]);
        assert_eq!(names("data.xp3"), ["scn", "d.txt", "startup.tjs"]);
        assert_eq!(names("bg.xp3"), ["sub", "b.txt", "bg1.png", "BG2.png"]);
        assert_eq!(names("aaa.xp3"), ["extra.txt", "p.txt"]);
        let top = crate::browse::tree::vfs_items(&g, "", &[]);
        assert!(top.iter().all(|it| it.kind == vnab_core::browse::ItemKind::Archive && it.tag.origin.is_none()));
        let scn = crate::browse::tree::vfs_items(&g, "data.xp3/scn", &[]);
        let it = scn.iter().find(|it| it.name == "a.txt.scn").unwrap();
        assert_eq!(it.tag.origin.as_ref().map(|o| o.label.as_str()), Some("update"));
        let bg = crate::browse::tree::vfs_items(&g, "bg.xp3", &[]);
        assert_eq!(bg.iter().find(|it| it.name == "BG2.png").and_then(|it| it.tag.origin.as_ref()).map(|o| o.label.as_str()), Some("update"));
    }

    /// 同一封包内不同目录的同名独立文件（如基础存储的 `bg/01.png` 和 `ev/01.png`）不可被自动路径表互吞删除。
    #[test]
    fn autopath_keeps_distinct_dirs_in_same_archive() {
        let t = crate::samples::TempDir::new("autopath_same_arc");
        let d = &t.0;
        let probe = "a longer text so that it can be used to choose the filter of the archive ......".as_bytes();
        let startup = "Storages.addAutoPath(\"bg/\");\r\nStorages.addAutoPath(\"ev/\");\r\n";
        create(
            &[("startup.tjs", startup.as_bytes(), false), ("bg/01.png", b"BG_01", false), ("ev/01.png", b"EV_01", false), ("p.txt", probe, true)],
            &Scheme::Plain,
            &d.join("data.xp3"),
        );
        let g = Game::open(Some(d.clone()), None).unwrap();
        let members = g.members();
        let &(ba, bi) = members.get("bg/01.png").expect("bg/01.png must stay in map");
        let &(ea, ei) = members.get("ev/01.png").expect("ev/01.png must stay in map");
        assert_eq!(g.archives[ba].read(bi).unwrap(), b"BG_01");
        assert_eq!(g.archives[ea].read(ei).unwrap(), b"EV_01");
        assert!(!g.shadowed(ba, bi) && !g.shadowed(ea, ei));
        // 裸文件名按最后挂载的自动路径（ev/）命中。
        assert_eq!(g.find("01.png"), Some((ea, ei)));
        assert_eq!(g.find("bg/01.png"), Some((ba, bi)));
        assert_eq!(g.find("ev/01.png"), Some((ea, ei)));
    }

    /// 跨封包补丁在基础封包存在多个同名子目录时仍能替换活跃目标，且被高修订补丁完全取代的旧修订封包从虚拟路径消失。
    #[test]
    fn rev_patch_supersedes_older_and_replaces_across_multi_dir_base() {
        let t = crate::samples::TempDir::new("rev_patch");
        let d = &t.0;
        let probe = "a longer text so that it can be used to choose the filter of the archive ......".as_bytes();
        let startup = r#"
Storages.addAutoPath("bg/");
Storages.addAutoPath("ev/");
try {
    var v0 = 0;
    var v1 = System.arcPath;
    var v2 = Storages.dirlist(v1);
    var v3;
    var v4 = -1;
    var v5 = /^patch@r([1-9][0-9]*)\.xp3$/;
    for(var v6 = v2.count - 1; v6 >= 0; v6--) {
        var v7 = (string v2[v6]).toLowerCase();
        if(v5.test(v7)) {
            var v8 = +v5.matches[1];
            if(v0) { v3.add([v8, v7]); } else if(v8 > v4) { v3 = v7; v4 = v8; }
        }
    }
    var v6 = -1;
    var v7 = "currev.ini";
    if(Storages.isExistentStorage(v7)) { v6 = +Scripts.evalStorage(v7); }
    Storages.addAutoPath(v1 + v3 + ">");
} catch {}
"#;
        create(
            &[
                ("startup.tjs", startup.as_bytes(), false),
                ("currev.ini", b"500\r\n", false),
                ("bg/01.png", b"BG_01", false),
                ("ev/01.png", b"EV_01", false),
                ("p.txt", probe, true),
            ],
            &Scheme::Plain,
            &d.join("data.xp3"),
        );
        create(&[("01.png", b"R550", false)], &Scheme::Plain, &d.join("patch@r550.xp3"));
        create(&[("01.png", b"R600", false), ("new.txt", b"brand_new", false)], &Scheme::Plain, &d.join("patch@r600.xp3"));
        let g = Game::open(Some(d.clone()), None).unwrap();
        let members = g.members();
        // bg/01.png 未被误吞；ev/01.png 被 patch@r600.xp3 替换。
        let &(ba, bi) = members.get("bg/01.png").unwrap();
        assert_eq!(g.archives[ba].read(bi).unwrap(), b"BG_01");
        let &(ea, ei) = members.get("ev/01.png").unwrap();
        assert_eq!(g.archives[ea].read(ei).unwrap(), b"R600");
        // patch@r550.xp3 全部成员已被 r600 取代，不在虚拟路径里残留。
        assert!(!members.keys().any(|k| k.starts_with("patch@r550.xp3>")));
        let r550 = g.archives.iter().position(|a| a.name() == "patch@r550.xp3").unwrap();
        assert_eq!(g.update(r550, 0).as_deref(), Some("patch@r600.xp3"));
        // patch@r600.xp3 独有的新文件保留在 patch@r600.xp3> 下。
        assert!(members.contains_key("patch@r600.xp3>new.txt"));
        assert!(!members.contains_key("patch@r600.xp3>01.png"));
    }

    /// 最小的 PE：一个节里放着 `marker`。
    pub fn pe_with(marker: &[u8]) -> Vec<u8> {
        let mut b = vec![0u8; 0x80];
        b[..2].copy_from_slice(b"MZ");
        b[0x3C..0x40].copy_from_slice(&0x40u32.to_le_bytes());
        b[0x40..0x44].copy_from_slice(b"PE\0\0");
        b[0x46..0x48].copy_from_slice(&1u16.to_le_bytes());
        b[0x58..0x5E].copy_from_slice(b".data\0");
        b[0x68..0x6C].copy_from_slice(&u32::try_from(marker.len()).unwrap().to_le_bytes());
        b[0x6C..0x70].copy_from_slice(&0x80u32.to_le_bytes());
        b.extend_from_slice(marker);
        b
    }

    /// 一层子目录里的封包算进来；子目录自己有引擎 exe 的是另一个游戏，它的封包不算（几作放在一个目录里时不混）。
    #[test]
    fn archives_skip_sub_folders_that_are_games() {
        let t = crate::samples::TempDir::new("subgame");
        let d = &t.0;
        let plain = crate::keys::Scheme::Plain;
        create(&[("a.txt", b"a", false)], &plain, &d.join("data.xp3"));
        create(&[("b.txt", b"b", false)], &plain, &d.join("arc").join("voice.xp3"));
        create(&[("c.txt", b"c", false)], &plain, &d.join("02#other").join("data.xp3"));
        std::fs::write(d.join("02#other").join("other.exe"), pe_with(b"tTVPXP3Archive TVP(KIRIKIRI)")).unwrap();
        assert_eq!(archives(d, &d.join("workplace")).unwrap(), [d.join("data.xp3"), d.join("arc").join("voice.xp3")]);
        // 只有子目录里有游戏、自己没有 exe 的父目录（合集目录）：目录布局不算证据，它不是单个游戏；
        // 每个子目录各自是一个游戏。
        let parent = crate::samples::TempDir::new("series");
        for g in ["01#a", "02#b"] {
            create(&[("x.txt", b"x", false)], &plain, &parent.0.join(g).join("data.xp3"));
            std::fs::write(parent.0.join(g).join("game.exe"), pe_with(b"tTVPXP3Archive TVP(KIRIKIRI)")).unwrap();
        }
        assert!(vnab_core::engine::Engine::layout_evidence(&crate::engine::KrkrEngine, &parent.0).unwrap().is_none());
        let task = vnab_core::Task::silent();
        assert!(!matches!(vnab_core::engine::identify_folder(&parent.0, &task).unwrap(), vnab_core::engine::Folder::Game(_)));
        let one = vnab_core::engine::identify(&parent.0.join("01#a"), &task).unwrap().unwrap();
        assert_eq!((one.engine.id(), one.root.clone()), ("krkr", parent.0.join("01#a")));
        let g = Game::open(Some(one.root), None).unwrap();
        assert_eq!(g.archives.len(), 1);
        let _ = std::fs::remove_dir_all(&t.0);
        let _ = std::fs::remove_dir_all(&parent.0);
    }

    /// `world_task` 取消时不得毒化实例缓存，且后续调用与重建实例的磁盘缓存均返回一致结果；
    /// `exclusive_names` 对 UTF-8 / UTF-16LE 均能正确命中并走缓存。
    #[test]
    fn world_task_cancel_and_exclusive_names_cache() {
        let t = make("world_exc_cache");
        let utf16 = |s: &str| [b"\xFF\xFE".to_vec(), crate::io::utf16_bytes(s)].concat();
        let prof_ks = utf16("@prof name=\"衣装\"\r\n[prof name='表情']\r\n");
        let plain_ks = b"@prof name=plain_group\r\n";
        create(&[("ui/prof16.ks", &prof_ks, true), ("ui/prof8.ks", plain_ks, true)], &Scheme::Plain, &t.0.join("ui.xp3"));

        let g = Game::open(Some(t.0.clone()), None).unwrap();
        let cancelled = Task::silent();
        cancelled.cancel();
        let err = g.world_task(&cancelled).unwrap_err();
        assert!(vnab_core::task::is_cancelled(&err), "{err:#}");

        // 取消不毒化缓存：随后正常调用成功，且重新打开的实例可命中磁盘缓存。
        let w1 = g.world_task(&Task::silent()).unwrap();
        assert_eq!(w1.shows("nm", &[("t", "綾")]).unwrap().name, Some(crate::kag::Name::Arg("t".into())));
        let g2 = Game::open(Some(t.0.clone()), None).unwrap();
        let w2 = g2.world().unwrap();
        assert_eq!(w2.shows("nm", &[("t", "綾")]).unwrap(), w1.shows("nm", &[("t", "綾")]).unwrap());

        let ex1 = g.exclusive_names().unwrap();
        assert!(ex1.contains("衣装") && ex1.contains("表情") && ex1.contains("plain_group"), "{ex1:?}");
        let ex2 = g2.exclusive_names().unwrap();
        assert_eq!(*ex1, *ex2);
    }

    /// 冷缓存下在 `-j 1`（单线程）与多线程 Rayon 并行迭代器内并发调用 `world()`、`exclusive_names()`、`dpak_refs()` 不得自死锁。
    #[test]
    fn world_and_lazy_caches_never_deadlock_in_rayon_pool() {
        use rayon::prelude::*;
        for threads in [1usize, 4usize] {
            let t = make(&format!("world_no_deadlock_j{threads}"));
            let utf16 = |s: &str| [b"\xFF\xFE".to_vec(), crate::io::utf16_bytes(s)].concat();
            let mut extra: Vec<(String, Vec<u8>)> = Vec::new();
            for k in 0..8 {
                extra.push((format!("ui/p{k}.ks"), utf16(&format!("@prof name=\"grp{k}\"\r\n[nm t=\"綾\"]\r\n"))));
                extra.push((format!("cg/c{k}.dref"), format!("psb://ev.dpak/k{k}\r\n").into_bytes()));
            }
            let members: Vec<(&str, &[u8], bool)> = extra.iter().map(|(n, b)| (n.as_str(), b.as_slice(), true)).collect();
            create(&members, &Scheme::Plain, &t.0.join("extra.xp3"));

            let g = Game::open(Some(t.0.clone()), None).unwrap();
            let pool = rayon::ThreadPoolBuilder::new().num_threads(threads).build().unwrap();
            let results: Vec<(bool, usize, usize)> = pool.install(|| {
                (0..16usize)
                    .into_par_iter()
                    .map(|_| {
                        let w = g.world().unwrap();
                        let ex = g.exclusive_names().unwrap();
                        let refs = g.dpak_refs().unwrap();
                        (w.shows("nm", &[("t", "綾")]).unwrap().name.is_some(), ex.len(), refs.len())
                    })
                    .collect()
            });
            assert_eq!(results.len(), 16);
            for (has_nm, ex_n, ref_n) in results {
                assert!(has_nm && ex_n == 8 && ref_n >= 8, "j={threads}: {has_nm}, {ex_n}, {ref_n}");
            }
        }
    }
}
