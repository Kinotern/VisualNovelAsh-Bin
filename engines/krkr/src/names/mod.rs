//! Hxv4 的名字：封包里只有目录和文件名的哈希，这里从游戏自己的脚本、剧本、文本里找出可能的名字，
//! 算哈希对上的就是（哈希相同才认，不会错）。认出来的缓存起来，下次直接用。
//!
//! 候选是资源里出现的每一个字串，加上引擎补扩展名的各种写法；图层表（PSD 的 txt、pbd）里的编号拼出图片名；KAG 宏里用参数拼的式子
//! 代入各处调用的值（[`macros`]）；认出来的文件名也当目录名试。
//! 认出一个文件可能带出更多名字，反复到没有新的为止。脚本里找不到了以后依次试：已认出的名字的编号变体、
//! 跨游戏名字池（[`pool`]）、同目录的分段重组（[`segments`]），哪一步有新的就回去接着找。每个名字记着从哪来（[`Source`]）。
//! 参考 vnlens 的 `vnlens-archive/src/krkr/names.rs`、`vnlens-script/src/krkr/names`（MIT）。

mod drawn;
mod macros;
pub mod meta;
pub mod pool;
pub mod segments;

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};

use rayon::prelude::*;
use vnab_core::log::count;
use vnab_core::task::Task;

use crate::hxv4::{Binding, DOMAIN, FileHasher, directory_hash_with, file_hash_with};
use crate::io::{hex, utf16_bytes};
use crate::pimg::Pimg;
use crate::xp3::Archive;

pub use pool::Pool;

/// 名字从哪来的（都是哈希匹配才认的，区别在候选从哪来）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, serde::Serialize, serde::Deserialize)]
pub enum Source {
    /// 游戏的脚本、剧本、表、文本、图和声音带的文字、exe 和插件里写着的（含拼接、引擎补的扩展名）。
    Script,
    /// 已认出的名字换一段编号。
    Numbered,
    /// 跨游戏名字池里的名字。
    Pool,
    /// 同目录已认出的名字分段重组。
    Segments,
    /// 导入的名单（`names import`、工作目录的 `analysis\names.txt`）。
    List,
}

impl Source {
    pub const ALL: [Self; 5] = [Self::Script, Self::Numbered, Self::Pool, Self::Segments, Self::List];

    /// 缓存里的写法。
    fn code(self) -> &'static str {
        match self {
            Self::Script => "script",
            Self::Numbered => "numbered",
            Self::Pool => "pool",
            Self::Segments => "segments",
            Self::List => "list",
        }
    }

    fn from_code(s: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|x| x.code() == s)
    }

    /// 短名字（行尾的标签、控制台的表）。
    pub fn label(self) -> &'static str {
        match self {
            Self::Script => tr!("脚本引用", "script reference"),
            Self::Numbered => tr!("编号变体", "numbered variant"),
            Self::Pool => tr!("跨游戏名称池", "cross-game name pool"),
            Self::Segments => tr!("分段重组", "recombined segments"),
            Self::List => tr!("导入的名称清单", "imported name list"),
        }
    }

    /// 悬停、信息行的说明。
    pub fn detail(self) -> &'static str {
        match self {
            Self::Script => tr!(
                "候选名取自游戏的脚本、剧本、数据表、文本或程序，文件名哈希与封包索引一致",
                "candidate taken from the game's scripts, scenarios, tables, text or programs; its file name hash matches the archive index"
            ),
            Self::Numbered => tr!(
                "已恢复的名称替换一段同宽编号得到，文件名哈希（256 位）与封包索引一致",
                "a recovered name with one number run replaced (same width); its 256-bit file name hash matches the archive index"
            ),
            Self::Pool => tr!(
                "取自其他已打开 KiriKiri 游戏的真实名称（跨游戏名称池），哈希与封包索引一致",
                "a real name from another opened KiriKiri game (cross-game pool); its hash matches the archive index"
            ),
            Self::Segments => tr!(
                "同一目录已恢复的名称按 _ 分段交叉组合得到，文件名哈希（256 位）与封包索引一致",
                "recombined from the `_` segments of recovered names in the same directory; its 256-bit file name hash matches the archive index"
            ),
            Self::List => tr!("取自导入的名称清单，哈希与封包索引一致", "from an imported name list; its hash matches the archive index"),
        }
    }
}

/// 哈希 → 名字，和名字从哪来。
#[derive(Debug, Clone)]
pub struct Names {
    /// 非默认的 Hxv4 媒体名后缀（空串表示默认 [`DOMAIN`]）。
    domain: String,
    /// 空目录名（根目录）在当前 `domain` 下的预计算哈希。
    root_hash: [u8; 8],
    dirs: HashMap<[u8; 8], String>,
    files: HashMap<[u8; 32], String>,
    dir_from: HashMap<[u8; 8], Source>,
    file_from: HashMap<[u8; 32], Source>,
}

impl Default for Names {
    fn default() -> Self {
        Self::with_domain(DOMAIN)
    }
}

fn root_hash_of(domain: &str) -> [u8; 8] {
    if domain.is_empty() || domain == DOMAIN {
        static ROOT: std::sync::OnceLock<[u8; 8]> = std::sync::OnceLock::new();
        *ROOT.get_or_init(|| directory_hash_with("", DOMAIN))
    } else {
        directory_hash_with("", domain)
    }
}

fn unhex<const N: usize>(s: &str) -> Option<[u8; N]> {
    if s.len() != N * 2 || !s.is_ascii() {
        return None;
    }
    let mut out = [0u8; N];
    for (i, b) in out.iter_mut().enumerate() {
        *b = u8::from_str_radix(s.get(i * 2..i * 2 + 2)?, 16).ok()?;
    }
    Some(out)
}

impl Names {
    /// 指定 Hxv4 媒体名后缀的空名单。
    #[must_use]
    pub fn with_domain(domain: &str) -> Self {
        let normalized = if domain.is_empty() || domain == DOMAIN { String::new() } else { domain.to_owned() };
        let root_hash = root_hash_of(&normalized);
        Self { domain: normalized, root_hash, dirs: HashMap::new(), files: HashMap::new(), dir_from: HashMap::new(), file_from: HashMap::new() }
    }

    /// 名字哈希使用的媒体名后缀。
    #[must_use]
    pub fn domain(&self) -> &str {
        if self.domain.is_empty() { DOMAIN } else { &self.domain }
    }

    pub fn is_empty(&self) -> bool {
        self.dirs.is_empty() && self.files.is_empty()
    }

    pub fn len(&self) -> usize {
        self.dirs.len() + self.files.len()
    }

    /// 读缓存，和工作目录里的 `analysis\names.txt`（每行 `哈希:名字`，别的工具导出的名单也是这种）。
    pub fn load(id: &str, work: &Path) -> Self {
        Self::load_with_domain(id, work, DOMAIN)
    }

    /// 已认出的文件名与目录名计数（用于分析缓存键）。
    pub fn counts(&self) -> (usize, usize) {
        (self.files.len(), self.dirs.len())
    }

    /// 按指定媒体名读缓存与 `analysis\names.txt`（自有缓存经单次整包摘要验签后直装，外部名单逐行复算哈希）。
    pub fn load_with_domain(id: &str, work: &Path, domain: &str) -> Self {
        let mut out = Self::with_domain(domain);
        if let Ok(Some(p)) = cache(id)
            && let Ok(t) = std::fs::read_to_string(&p)
        {
            out.merge_cache(&t);
        }
        let external = vnab_core::workplace::ANALYSIS_NAMES.under(work);
        match std::fs::read_to_string(&external) {
            Ok(t) => {
                out.merge(&t);
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => {}
        }
        out
    }

    fn parse_entry_line(line: &str) -> Option<(&str, &str, Source)> {
        let (hash, name) = line.trim_start_matches('\u{FEFF}').split_once(':')?;
        let name = name.trim_end_matches('\r');
        let (name, from) = match name.rsplit_once('\t').and_then(|(n, c)| Some((n, Source::from_code(c)?))) {
            Some(x) => x,
            None => (name, Source::List),
        };
        Some((hash, name, from))
    }

    /// 读取自有缓存：必须带 `#vnab-names-v1\t<domain>\t<blake2s256>` 校验头且整包摘要与当前 domain 一致；
    /// 头或摘要不符直接丢弃缓存（返回 0）。
    fn merge_cache(&mut self, text: &str) -> usize {
        const PREFIX: &str = "#vnab-names-v1\t";
        let trimmed = text.trim_start_matches('\u{FEFF}');
        let Some((header, body)) = trimmed.split_once('\n') else {
            return 0;
        };
        let Some(rest) = header.trim_end_matches('\r').strip_prefix(PREFIX) else {
            return 0;
        };
        let Some((hdr_domain, hdr_hex)) = rest.rsplit_once('\t') else {
            return 0;
        };
        let Some(expected) = unhex::<32>(hdr_hex) else {
            return 0;
        };
        if hdr_domain != self.domain() {
            return 0;
        }
        let actual: [u8; 32] = <blake2::Blake2s256 as blake2::Digest>::digest(body.as_bytes()).into();
        if actual != expected {
            return 0;
        }
        let before = self.len();
        for line in body.lines() {
            let Some((hash, name, from)) = Self::parse_entry_line(line) else { continue };
            if let Some(h) = unhex::<32>(hash) {
                if let std::collections::hash_map::Entry::Vacant(v) = self.files.entry(h) {
                    v.insert(name.to_owned());
                    self.file_from.insert(h, from);
                }
            } else if let Some(h) = unhex::<8>(hash)
                && let std::collections::hash_map::Entry::Vacant(v) = self.dirs.entry(h)
            {
                v.insert(name.to_owned());
                self.dir_from.insert(h, from);
            }
        }
        self.len() - before
    }

    /// 加一个文件名；已有的不换。返回是不是新的。
    fn put_file(&mut self, name: String, from: Source) -> bool {
        let h = file_hash_with(&name, self.domain());
        if self.files.contains_key(&h) {
            return false;
        }
        self.files.insert(h, name);
        self.file_from.insert(h, from);
        true
    }

    fn put_dir(&mut self, name: String, from: Source) -> bool {
        let h = directory_hash_with(&name, self.domain());
        if self.dirs.contains_key(&h) {
            return false;
        }
        self.dirs.insert(h, name);
        self.dir_from.insert(h, from);
        true
    }

    /// 合并一份名单；名字和哈希不匹配的行不要。行尾可以有 `\t来源`（缓存这样写），没有的算导入的名单。返回加了几个。
    pub fn merge(&mut self, text: &str) -> usize {
        enum Verified<'a> {
            File([u8; 32], &'a str, Source),
            Dir([u8; 8], &'a str, Source),
        }
        let before = self.len();
        let domain = self.domain();
        let domain_utf16 = utf16_bytes(domain);
        let lines: Vec<&str> = text.lines().collect();
        let verified: Vec<Verified<'_>> = lines
            .par_iter()
            .filter_map(|&line| {
                let (hash, name, from) = Self::parse_entry_line(line)?;
                if let Some(h) = unhex::<32>(hash) {
                    let mut hasher = FileHasher::new();
                    hasher.update_str(name);
                    (hasher.finish_with(&domain_utf16) == h).then_some(Verified::File(h, name, from))
                } else if let Some(h) = unhex::<8>(hash) {
                    (directory_hash_with(name, domain) == h).then_some(Verified::Dir(h, name, from))
                } else {
                    None
                }
            })
            .collect();
        for entry in verified {
            match entry {
                Verified::File(h, name, from) => {
                    if let std::collections::hash_map::Entry::Vacant(v) = self.files.entry(h) {
                        v.insert(name.to_owned());
                        self.file_from.insert(h, from);
                    }
                }
                Verified::Dir(h, name, from) => {
                    if let std::collections::hash_map::Entry::Vacant(v) = self.dirs.entry(h) {
                        v.insert(name.to_owned());
                        self.dir_from.insert(h, from);
                    }
                }
            }
        }
        self.len() - before
    }

    /// 名单的文本（每行 `哈希:名字`，别的工具也认）。
    pub fn to_text(&self) -> String {
        self.lines(false)
    }

    /// 缓存的文本：首行带 domain 与整包 BLAKE2s-256 摘要，正文每行带 `\t来源`（向下兼容逐行 `merge`）。
    fn to_cache(&self) -> String {
        let body = self.lines(true);
        let digest: [u8; 32] = <blake2::Blake2s256 as blake2::Digest>::digest(body.as_bytes()).into();
        format!("#vnab-names-v1\t{}\t{}\n{body}", self.domain(), hex(&digest))
    }

    fn lines(&self, from: bool) -> String {
        let tail = |s: Option<&Source>| if from { s.map_or(String::new(), |s| format!("\t{}", s.code())) } else { String::new() };
        let mut lines: Vec<String> = self.dirs.iter().map(|(h, n)| format!("{}:{n}{}", hex(h), tail(self.dir_from.get(h)))).collect();
        lines.sort();
        let mut files: Vec<String> = self.files.iter().map(|(h, n)| format!("{}:{n}{}", hex(h), tail(self.file_from.get(h)))).collect();
        files.sort();
        lines.extend(files);
        lines.join("\n") + "\n"
    }

    /// 存进缓存（先写唯一临时文件再原子换名）；返回存在哪（没有缓存目录的测试里不存）。
    pub fn save(&self, id: &str) -> anyhow::Result<Option<PathBuf>> {
        let Some(p) = cache(id)? else { return Ok(None) };
        let data = self.to_cache();
        vnab_kit::incremental::atomic_write(&p, |tmp| crate::fsx::write(tmp, data.as_bytes()))?;
        Ok(Some(p))
    }

    /// 一个成员的名字；目录、文件名没认出来的部分还是哈希。
    pub fn resolve(&self, b: &Binding) -> String {
        let dir = if b.directory == self.root_hash {
            String::new()
        } else {
            self.dirs.get(&b.directory).map_or_else(|| hex(&b.directory), |d| d.trim_matches('/').to_owned())
        };
        let file = self.files.get(&b.file).cloned().unwrap_or_else(|| hex(&b.file));
        if dir.is_empty() { file } else { format!("{dir}/{file}") }
    }

    /// 文件名认出来了没有。
    pub fn known(&self, b: &Binding) -> bool {
        self.files.contains_key(&b.file)
    }

    /// 文件名从哪来的（没认出的没有）。
    pub fn source(&self, b: &Binding) -> Option<Source> {
        self.file_from.get(&b.file).copied()
    }

    /// 各来源认出的（目录数，文件名数）。
    pub fn by_source(&self) -> BTreeMap<Source, (usize, usize)> {
        let mut out: BTreeMap<Source, (usize, usize)> = BTreeMap::new();
        for s in self.dir_from.values() {
            out.entry(*s).or_default().0 += 1;
        }
        for s in self.file_from.values() {
            out.entry(*s).or_default().1 += 1;
        }
        out
    }

    /// Hxv4 封包里不同的（文件名哈希，目录哈希）各有多少、认出了多少：((认出的文件名, 全部), (认出的目录, 全部))。
    /// 根目录（空名字）不算。
    pub fn tally<A: std::borrow::Borrow<Archive>>(&self, archives: &[A]) -> ((usize, usize), (usize, usize)) {
        let (mut files, mut dirs) = (HashSet::new(), HashSet::new());
        for e in archives.iter().map(std::borrow::Borrow::borrow).filter(|a| a.is_hxv4()).flat_map(|a| &a.entries).filter(|e| !e.notice) {
            for b in &e.bindings {
                files.insert(b.file);
                if b.directory != self.root_hash {
                    dirs.insert(b.directory);
                }
            }
        }
        let known_files = files.iter().filter(|f| self.files.contains_key(*f)).count();
        let known_dirs = dirs.iter().filter(|d| self.dirs.contains_key(*d)).count();
        ((known_files, files.len()), (known_dirs, dirs.len()))
    }

    /// [`Self::resolve`] 给的名字里，目录、文件名还是不是哈希。
    pub fn hashed(&self, b: &Binding) -> crate::xp3::Hashed {
        crate::xp3::Hashed { dir: b.directory != self.root_hash && !self.dirs.contains_key(&b.directory), file: !self.known(b) }
    }
}

/// 名字缓存的位置：按密钥分，与游戏目录在哪无关。
fn cache(id: &str) -> anyhow::Result<Option<PathBuf>> {
    /// 找名字的办法的版本：改了就重新找。
    const VERSION: u32 = 7;
    Ok(dir()?.map(|d| d.join(format!("{id}.{VERSION}.txt"))))
}

/// 名字缓存和名字池放的目录：本地缓存池的 `engine/krkr/names`。
#[cfg(not(test))]
pub fn dir() -> anyhow::Result<Option<PathBuf>> {
    Ok(Some(vnab_core::cache::dir(vnab_core::cache::Scope::engine("krkr", "names"))?))
}

/// 测试里不碰本地缓存池：默认没有（不读不写缓存、名字池），要用的测试在 [`TEST_DIR`] 里给一个临时目录。
#[cfg(test)]
pub fn dir() -> anyhow::Result<Option<PathBuf>> {
    Ok(TEST_DIR.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone())
}

#[cfg(test)]
pub static TEST_DIR: std::sync::Mutex<Option<PathBuf>> = std::sync::Mutex::new(None);

/// 引擎找资源时会补的扩展名，和编译后的剧本、声音、光标的附属文件。
const SUFFIXES: [&str; 46] = [
    ".png",
    ".tlg",
    ".jpg",
    ".jpeg",
    ".bmp",
    ".webp",
    ".jxr",
    ".pimg",
    ".psd",
    ".psb",
    ".mtn",
    ".stand",
    ".stage",
    ".sinfo",
    ".event",
    ".asd",
    ".pbd",
    ".dref",
    ".dpak",
    ".emf",
    ".cur",
    ".ani",
    ".ico",
    ".ogg",
    ".opus",
    ".wav",
    ".tcw",
    ".ogg.sli",
    ".opus.sli",
    ".wav.sli",
    ".tcw.sli",
    ".mpg",
    ".wmv",
    ".mp4",
    ".webm",
    ".amv",
    ".tjs",
    ".ks",
    ".txt",
    ".csv",
    ".ini",
    ".func",
    ".scn",
    ".ks.scn",
    ".txt.scn",
    ".sli",
];

/// 已知单扩展名之后仍可能叠加的 KiriKiri 真实双扩展名后缀（如 `.ogg.sli`、`.ks.scn`、`.txt.scn`）。
const DOUBLE_SUFFIXES: [&str; 2] = [".sli", ".scn"];

/// 叶名是否已带有已知的单扩展名（不区分大小写，且主干非空）。
fn has_known_ext(leaf: &str) -> bool {
    leaf.rsplit_once('.').is_some_and(|(stem, ext)| !stem.is_empty() && SINGLE_EXTS.iter().any(|k| ext.eq_ignore_ascii_case(k)))
}

/// 标准化一个候选字串并枚举去重后的拼法（原样/小写 × 完整/去掉匹配封包名首段），供 `Hunt::try_all` 与单元测试共用。
fn visit_spellings(raw: &str, arcs: &HashSet<String>, mut visit: impl FnMut(&str)) {
    let trimmed = raw.trim().trim_matches('\0');
    let owned;
    let normalized: &str = if trimmed.contains('\\') {
        owned = trimmed.replace('\\', "/");
        &owned
    } else {
        trimmed
    };
    if normalized.is_empty() || normalized.len() > 260 || normalized.chars().any(char::is_control) {
        return;
    }
    let mut v = normalized;
    if let Some((_, tail)) = v.split_once("://") {
        v = tail;
    }
    if let Some((_, tail)) = v.rsplit_once('>') {
        v = tail;
    }
    v = v.trim_start_matches("./").trim_start_matches('/');
    let inside = v.split_once('/').filter(|(head, rest)| !rest.is_empty() && arcs.contains(&head.to_lowercase())).map(|(_, rest)| rest);
    let mut seen: [Option<std::borrow::Cow<'_, str>>; 4] = [None, None, None, None];
    let mut count = 0usize;
    for body in std::iter::once(v).chain(inside) {
        let low = body.to_lowercase();
        let pair = [std::borrow::Cow::Borrowed(body), if low == body { std::borrow::Cow::Borrowed(body) } else { std::borrow::Cow::Owned(low) }];
        for s in pair {
            if !seen[..count].iter().flatten().any(|x| x.as_ref() == s.as_ref()) {
                visit(&s);
                if let Some(slot) = seen.get_mut(count) {
                    *slot = Some(s);
                    count += 1;
                }
            }
        }
    }
}

/// 正式探测与单元测试共用的候选形态枚举，避免两套候选生成逻辑分叉。
enum CandidatePart<'a> {
    Dir(&'a str),
    DirSlash(&'a str),
    File(&'a str),
    LeafWithSuffixes { leaf: &'a str, double: bool },
    StemWithSuffixes(&'a str),
}

fn visit_candidate_parts(raw: &str, arcs: &HashSet<String>, want_dirs: bool, want_files: bool, mut emit: impl FnMut(CandidatePart<'_>)) {
    visit_spellings(raw, arcs, |s| {
        let dir = s.trim_end_matches('/');
        if want_dirs {
            emit(CandidatePart::DirSlash(dir));
            if !dir.is_empty() {
                emit(CandidatePart::Dir(dir));
            }
            for (i, _) in s.match_indices('/') {
                if let Some(p) = s.get(..=i) {
                    emit(CandidatePart::Dir(p));
                }
                if let Some(p) = s.get(..i) {
                    emit(CandidatePart::Dir(p));
                }
            }
        }
        if want_files {
            // `psb://包.dpak/图` 里的包本身也是文件。
            for part in s.split('/').rev().skip(1).filter(|p| p.contains('.')) {
                emit(CandidatePart::File(part));
            }
            let leaf = dir.rsplit('/').next().unwrap_or(dir);
            if !leaf.is_empty() {
                emit(CandidatePart::LeafWithSuffixes { leaf, double: has_known_ext(leaf) });
                let stem = leaf.rsplit_once('.').map_or(leaf, |x| x.0);
                if stem != leaf {
                    emit(CandidatePart::StemWithSuffixes(stem));
                }
            }
        }
    });
}

/// 一个字串的全部候选：(是不是目录, 名字)。与 [`Hunt::try_all`] 共用 [`visit_candidate_parts`]。
#[cfg(test)]
fn candidates(raw: &str, arcs: &HashSet<String>, accept: &mut dyn FnMut(bool, &str)) {
    visit_candidate_parts(raw, arcs, true, true, |part| match part {
        CandidatePart::Dir(d) => accept(true, d),
        CandidatePart::DirSlash(d) => accept(true, &format!("{d}/")),
        CandidatePart::File(f) => accept(false, f),
        CandidatePart::LeafWithSuffixes { leaf, double } => {
            accept(false, leaf);
            let leaf_suffixes: &[&str] = if double { &DOUBLE_SUFFIXES } else { &SUFFIXES };
            for suffix in leaf_suffixes {
                accept(false, &format!("{leaf}{suffix}"));
            }
        }
        CandidatePart::StemWithSuffixes(stem) => {
            for suffix in SUFFIXES {
                accept(false, &format!("{stem}{suffix}"));
            }
        }
    });
}

/// 严格解得开的文本：有记号的按记号；没有记号的在 cp932、UTF-8 里逐个试，解得开（编回去逐字节相同）的都要
/// （两种都解得开时 [`crate::text::decode`] 不替人选，这里两种都拿来找候选：哈希匹配才认）。
fn decodings(bytes: &[u8]) -> Vec<String> {
    use vnab_core::encoding::{Codepage, clean, decode};
    if let Ok(t) = crate::text::decode(bytes, None) {
        return if t.lossy { Vec::new() } else { vec![t.text] };
    }
    if crate::text::is_text(bytes) || bytes.contains(&0) {
        return Vec::new();
    }
    let mut out: Vec<String> = Vec::new();
    for cp in [Codepage::Cp932, Codepage::Utf8] {
        if clean(bytes, cp) {
            let t = decode(bytes, cp);
            if !out.contains(&t) {
                out.push(t);
            }
        }
    }
    out
}

/// 图、声音带的文字（PNG 的文字块、Ogg 的注释）里的词（不做舞台定义 `TIME` 展开）。
fn words(list: &[String]) -> Vec<String> {
    let mut out = BTreeSet::new();
    tokens_raw(&list.join("\n"), &mut out);
    out.into_iter().collect()
}

/// 跨文件模板与短后缀在 [`drawn::Drawn::patterns`] 里的标记。
const PAT_SEP: char = '\u{1f}';
const WORD_TAIL: char = '\u{1e}';

/// 单个扩展名集合（用于从日文提示或连续文本中抽嵌入的 `<名>.<扩展名>`）。
const SINGLE_EXTS: [&str; 40] = [
    "png", "tlg", "jpg", "jpeg", "bmp", "webp", "jxr", "pimg", "psd", "psb", "mtn", "stand", "stage", "sinfo", "event", "asd", "pbd", "dref", "dpak", "emf",
    "cur", "ani", "ico", "ogg", "opus", "wav", "tcw", "mpg", "wmv", "mp4", "webm", "amv", "tjs", "ks", "txt", "csv", "ini", "func", "scn", "sli",
];

fn encode_pattern(prefix: &str, suffix: &str) -> String {
    format!("{prefix}{PAT_SEP}{suffix}")
}

fn encode_word_tail(tail: &str) -> String {
    format!("{WORD_TAIL}{tail}")
}

/// 合法的文件名片段（不含空白、控制符或脚本语法标点）。
fn valid_frag(s: &str) -> bool {
    s.len() <= 64
        && !s.chars().any(|c| {
            c.is_whitespace()
                || c.is_control()
                || matches!(c, '"' | '\'' | ';' | '=' | '(' | ')' | '[' | ']' | '{' | '}' | '|' | '*' | '?' | '<' | '>' | ',' | ':' | '%')
        })
}

/// 合法的叶名片段（再排除路径分隔符）。
fn valid_leaf_frag(s: &str) -> bool {
    valid_frag(s) && !s.contains(['/', '\\'])
}

/// 脚本引号内短 `_后缀` 字面值（如 `_smp`、`_sel`、`_opt`、`_high`、`_trial`）。
fn is_word_tail(s: &str) -> bool {
    s.starts_with('_') && (2..=16).contains(&s.len()) && !s.contains("__") && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

/// 以 `_` 结尾的 ASCII 前缀字面值（如 `script_`、`trans_`、`k2compat_`）。
fn is_prefix_word(s: &str) -> bool {
    s.ends_with('_')
        && (3..=24).contains(&s.len())
        && s.as_bytes().first().is_some_and(u8::is_ascii_alphabetic)
        && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

/// 从连续文本（如日文警告 `"emotetalk.tjsの機能は..."`）里抽嵌入的 ASCII `<名>.<已知扩展名>`。
fn embedded_files(text: &str, out: &mut BTreeSet<String>) {
    let bytes = text.as_bytes();
    for (dot, _) in text.match_indices('.') {
        let mut l = dot;
        while l > 0 && bytes.get(l - 1).is_some_and(|&b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-') {
            l -= 1;
        }
        if l == dot || dot - l > 64 {
            continue;
        }
        let mut r = dot + 1;
        while r < bytes.len() && bytes.get(r).is_some_and(u8::is_ascii_alphanumeric) {
            r += 1;
        }
        let ext_len = r - (dot + 1);
        if !(2..=5).contains(&ext_len) {
            continue;
        }
        if let Some(ext) = text.get(dot + 1..r)
            && SINGLE_EXTS.iter().any(|k| ext.eq_ignore_ascii_case(k))
            && let Some(whole) = text.get(l..r)
        {
            out.insert(whole.to_owned());
        }
    }
}

/// 从脚本文本行中抽出所有引号字面值。
fn extract_quoted(text: &str) -> Vec<String> {
    let mut out = BTreeSet::new();
    for line in text.lines() {
        for q in ['"', '\''] {
            for s in line.split(q).skip(1).step_by(2) {
                if !s.is_empty() && s.len() <= 128 {
                    out.insert(s.to_owned());
                }
            }
        }
    }
    out.into_iter().collect()
}

/// 解析单个 printf 占位符的格式串：返回
/// - `SingleInt(head, width, hex, tail)`（如 `"scnsel_page%d"`、`"st_%02d"`）
/// - `SingleStr(head, tail)`（如 `"cursor_%s_hand.cur"`、`"%smode.csv"`）
/// - `StrInt(sep, width)`（如 `"%s%03d"`、`"%s%d"`、`"%s_%02d"`）。
enum PrintfKind<'a> {
    SingleInt(&'a str, usize, bool, &'a str),
    SingleStr(&'a str, &'a str),
    StrInt(&'a str, usize),
}

fn parse_printf_spec(s: &str, start: usize) -> Option<(char, usize, usize)> {
    let bytes = s.as_bytes();
    let mut i = start + 1;
    let mut zero = false;
    if bytes.get(i) == Some(&b'0') {
        zero = true;
        i += 1;
    }
    let mut width = 0usize;
    while let Some(&b) = bytes.get(i).filter(|b| b.is_ascii_digit()) {
        width = width.saturating_mul(10).saturating_add(usize::from(b - b'0'));
        i += 1;
    }
    let spec = char::from(*bytes.get(i)?);
    if matches!(spec, 's' | 'd' | 'i' | 'u' | 'x' | 'X') { Some((spec, if zero { width.min(6) } else { 0 }, i + 1)) } else { None }
}

fn classify_printf(s: &str) -> Option<PrintfKind<'_>> {
    if !s.contains('%') || s.len() > 80 {
        return None;
    }
    let bytes = s.as_bytes();
    let mut specs: Vec<(usize, char, usize, usize)> = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if bytes.get(i + 1) == Some(&b'%') {
                i += 2;
                continue;
            }
            let (ch, w, end) = parse_printf_spec(s, i)?;
            specs.push((i, ch, w, end));
            i = end;
            if specs.len() > 2 {
                return None;
            }
        } else {
            i += 1;
        }
    }
    match specs.as_slice() {
        [(at, 's', _, end)] => {
            let (head, tail) = (s.get(..*at)?, s.get(*end..)?);
            ((!head.is_empty() || !tail.is_empty()) && valid_frag(head) && valid_leaf_frag(tail)).then_some(PrintfKind::SingleStr(head, tail))
        }
        [(at, ch @ ('d' | 'i' | 'u' | 'x' | 'X'), w, end)] => {
            let (head, tail) = (s.get(..*at)?, s.get(*end..)?);
            let hex = matches!(ch, 'x' | 'X');
            ((!head.is_empty() || !tail.is_empty()) && valid_frag(head) && valid_leaf_frag(tail)).then_some(PrintfKind::SingleInt(head, *w, hex, tail))
        }
        [(0, 's', _, end1), (at2, 'd' | 'i' | 'u', w, end2)] if *end2 == s.len() => {
            let sep = s.get(*end1..*at2)?;
            (sep.len() <= 4 && valid_leaf_frag(sep)).then_some(PrintfKind::StrInt(sep, *w))
        }
        _ => None,
    }
}

/// 同一文件内展开 printf 模板、TJS `${...}` 模板与字符码拼接，并把 `%s` 模板记入跨文件 `patterns`。
fn expand_file_patterns(quoted: &[String], file_tokens: &BTreeSet<String>, has_char_arith: bool, out: &mut BTreeSet<String>, patterns: &mut BTreeSet<String>) {
    let short_quoted: Vec<&str> = quoted
        .iter()
        .map(String::as_str)
        .filter(|w| (1..=20).contains(&w.len()) && !w.contains(['/', '\\', '.', '%', '$']) && valid_leaf_frag(w))
        .take(80)
        .collect();
    let mut comp_formats: BTreeSet<(String, usize)> = BTreeSet::new();
    let mut dollar_count = 0usize;

    for s in quoted.iter().chain(file_tokens.iter().filter(|t| t.contains("${"))) {
        // 1. printf 格式串（数字只展开前几个，其余由 `numbered` 补全）。
        if let Some(kind) = classify_printf(s) {
            match kind {
                PrintfKind::SingleInt(head, width, is_hex, tail) => {
                    for v in 0..=2usize {
                        let num = match (is_hex, width) {
                            (false, 0) => v.to_string(),
                            (false, w) => format!("{v:0w$}"),
                            (true, 0) => format!("{v:x}"),
                            (true, w) => format!("{v:0w$x}"),
                        };
                        out.insert(format!("{head}{num}{tail}"));
                    }
                }
                PrintfKind::SingleStr(head, tail) => {
                    if !tail.is_empty() || head.ends_with('_') {
                        for w in &short_quoted {
                            out.insert(format!("{head}{w}{tail}"));
                        }
                        if !tail.is_empty() {
                            for c in ('0'..='9').chain('a'..='z') {
                                out.insert(format!("{head}{c}{tail}"));
                            }
                        }
                        let leaf_head = head.rsplit(['/', '\\']).next().unwrap_or(head);
                        if (!leaf_head.is_empty() || !tail.is_empty()) && valid_leaf_frag(leaf_head) && valid_leaf_frag(tail) {
                            patterns.insert(encode_pattern(leaf_head, tail));
                        }
                    }
                }
                PrintfKind::StrInt(sep, width) => {
                    comp_formats.insert((sep.to_owned(), width));
                }
            }
        }
        // 2. TJS `@"...${expr}..."` / CSV 内嵌 `${...}` 单占位模板。
        if dollar_count < 64
            && let Some((head, rest)) = s.split_once("${")
            && let Some((_, tail)) = rest.split_once('}')
            && !tail.contains("${")
            && (!head.is_empty() || !tail.is_empty())
            && valid_frag(head)
            && valid_leaf_frag(tail)
        {
            dollar_count += 1;
            for v in 0..=10usize {
                out.insert(format!("{head}{v}{tail}"));
            }
            for v in 0..=2usize {
                out.insert(format!("{head}{v:02}{tail}"));
                out.insert(format!("{head}{v:03}{tail}"));
            }
            for w in &short_quoted {
                out.insert(format!("{head}{w}{tail}"));
            }
        }
    }

    // 3. 文件内 `"%s%03d"` / `"%s%d"` 或 `prefix + $(#'1' + ...)` 搭配本文件短前缀字面值（其余编号由 `numbered` 补全）。
    if !comp_formats.is_empty() || has_char_arith {
        let prefixes: Vec<&str> = short_quoted.iter().copied().filter(|q| q.len() >= 2).collect();
        for (sep, width) in &comp_formats {
            for p in &prefixes {
                for v in 0..=3usize {
                    if *width == 0 {
                        out.insert(format!("{p}{sep}{v}"));
                    } else {
                        out.insert(format!("{p}{sep}{v:0width$}"));
                    }
                }
            }
        }
        if has_char_arith {
            for p in prefixes.iter().filter(|p| p.ends_with('_') || p.bytes().last().is_some_and(|b| b.is_ascii_alphabetic())) {
                for v in 0..=5usize {
                    out.insert(format!("{p}{v}"));
                }
            }
        }
    }
}

/// 一个资源里出现的字串（和它叫什么无关的）；不认识的种类没有。`table`：它是图层表（数据包的图层表、PSD 导出的
/// `#layer_type` 文本），图名要按它自己的名字算（[`table_names`]）；`macros`：KAG 宏里用参数拼的式子与调用链（[`macros`]）。
fn strings(bytes: &[u8]) -> drawn::Drawn {
    let mut out = BTreeSet::new();
    let mut table = false;
    let mut macros = Vec::new();
    let mut patterns = BTreeSet::new();
    if crate::tjs2::is_tjs2(bytes) {
        let list = crate::tjs2::strings(bytes).unwrap_or_default();
        joined(&list, &mut out);
        // TJS2 常量池里嵌入在日文消息中的 `<名>.<扩展名>`（如 `"emotetalk.tjsの機能は..."`）与冒号前短名（如 `"GFX_Texture: ..."`）。
        for s in &list {
            embedded_files(s, &mut out);
            if let Some((head, _)) = s.split_once(':') {
                let h = head.trim();
                if (2..=48).contains(&h.len()) && valid_leaf_frag(h) {
                    out.insert(h.to_owned());
                }
            }
        }
        let mut extra = BTreeSet::new();
        expand_file_patterns(&list, &out, false, &mut extra, &mut patterns);
        out.extend(extra);
        // 代码里一步步拼出来的（`"image/" + 名字 + ".png"`）、动态空位模板（`"k2compat_" + arg0 + ".tjs"`）与 `const` 短 `_后缀`。
        if let Ok(pat) = crate::tjs2::concat_patterns(bytes) {
            out.extend(pat.exact);
            for (p, s) in pat.holes {
                patterns.insert(encode_pattern(&p, &s));
            }
            for w in pat.word_tails {
                patterns.insert(encode_word_tail(&w));
            }
        }
        // KAGEX `getFunction(name, dir, prefix)`（如 `world.tjs` 传 `"script_"`、`"trans_"`，加载 `.tjs` / `.func`）。
        if list.iter().any(|s| s == "getFunction") {
            for s in &list {
                if is_prefix_word(s) {
                    patterns.insert(encode_pattern(s, ".tjs"));
                    patterns.insert(encode_pattern(s, ".func"));
                }
            }
        }
        out.extend(list);
    } else if crate::psb::is_psb(bytes) {
        if let Ok(list) = crate::psb::strings_only(bytes) {
            for s in list {
                embedded_files(&s, &mut out);
                out.insert(s);
            }
        }
    } else if crate::datapack::is_datapack(bytes) {
        if let Ok(p) = crate::datapack::Pack::parse(bytes, b"") {
            table = matches!(Pimg::from_table(p.value.list().unwrap_or_default(), "_"), Ok(Some(_)));
            // 数据包里的全部字串和键名（界面布局里的部件名、图名、调用的函数）。
            let mut all = Vec::new();
            p.value.each_str(&mut |s, _| all.push(s.to_owned()));
            // KAGEX uipsd 打包界面（`.pbd`）的 `holdimage` 记着 `<主干>__pack`（打包图名），去掉 `__pack` 即界面存储主干。
            for s in &all {
                let base = s.rsplit_once('.').map_or(s.as_str(), |(a, _)| a);
                if let Some(stem) = base.strip_suffix("__pack").filter(|b| !b.is_empty()) {
                    out.insert(stem.to_owned());
                }
            }
            tokens(&all.join("\n"), &mut out);
            out.extend(all);
        }
    } else if bytes.starts_with(b"\x89PNG") {
        tokens(&meta::png_text(bytes).join("\n"), &mut out);
    } else if crate::tlg::is_tlg(bytes) {
        if let Ok(tags) = crate::tlg::tags(bytes) {
            tokens(&tags.into_iter().flat_map(|(k, v)| [k, v]).collect::<Vec<_>>().join("\n"), &mut out);
        }
    } else {
        // 没有记号的文本：在 cp932、UTF-8 里严格地试，解得开才找。找出来的只是候选，要哈希对上才认。
        for t in decodings(bytes) {
            table |= t.starts_with("#layer_type\t");
            let mut file_tokens = BTreeSet::new();
            tokens(&t, &mut file_tokens);
            let quoted = extract_quoted(&t);
            for q in &quoted {
                if is_word_tail(q) {
                    patterns.insert(encode_word_tail(q));
                }
            }
            let mut extra = BTreeSet::new();
            expand_file_patterns(&quoted, &file_tokens, t.contains("$(#"), &mut extra, &mut patterns);
            out.extend(file_tokens);
            out.extend(extra);
            // KAG 宏里用参数拼的式子、宏间调用链与标签常量表达式。
            let (m_entries, m_consts) = macros::extract(&t);
            macros.extend(m_entries);
            out.extend(m_consts);
        }
    }
    macros.sort();
    macros.dedup();
    drawn::Drawn { strings: out.into_iter().collect(), table, macros, patterns: patterns.into_iter().collect() }
}

fn strip_ext_ignore_ascii_case<'a>(s: &'a str, ext: &str) -> Option<&'a str> {
    let cut = s.len().checked_sub(ext.len())?;
    s.get(cut..)?.eq_ignore_ascii_case(ext).then(|| s.get(..cut)).flatten()
}

/// 图层表里的图名：数据包的图层表（`<表名>.pbd`）按表算；PSD 导出的图层表（`<表名>.txt`）第 10 列是图层编号，
/// 图是 `<表名>_<编号>.tlg`。`name` 是表的名字（认出来以后才算得了），扩展名不分大小写。
fn table_names(bytes: &[u8], name: &str) -> Vec<String> {
    let leaf = name.rsplit('/').next().unwrap_or(name);
    let mut out = BTreeSet::new();
    if let Some(base) = strip_ext_ignore_ascii_case(leaf, ".pbd")
        && crate::datapack::is_datapack(bytes)
        && let Ok(p) = crate::datapack::Pack::parse(bytes, b"")
        && let Ok(Some(t)) = Pimg::from_table(p.value.list().unwrap_or_default(), base)
    {
        out.extend(t.layers.into_iter().filter_map(|l| l.resource));
    }
    if let Some(base) = strip_ext_ignore_ascii_case(leaf, ".txt") {
        for text in decodings(bytes).iter().filter(|t| t.starts_with("#layer_type\t")) {
            for id in text.lines().filter_map(|l| l.split('\t').nth(9)).filter(|id| !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit())) {
                out.insert(format!("{base}_{id}.tlg"));
            }
        }
    }
    out.into_iter().collect()
}

/// 脚本里拼出来的名字：`"前缀_" + 词`（两半都是同一个脚本里的字串）。
fn joined(list: &[String], out: &mut BTreeSet<String>) {
    let word = |s: &&String| !s.is_empty() && s.len() <= 32 && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_');
    let prefixes: Vec<&String> = list.iter().filter(|s| s.ends_with('_') && s.len() > 2).filter(word).take(32).collect();
    if !prefixes.is_empty() {
        for w in list.iter().filter(word).take(2000) {
            out.extend(prefixes.iter().map(|p| format!("{p}{w}")));
        }
    }
}

/// 一行源码里用 `+` 接起来的字串字面值（`"bg" + "01" + ".png"`，中间只有空白和 `+`）接成的整串。
fn literal_sums(line: &str) -> Vec<String> {
    let mut out = Vec::new();
    let (mut sum, mut parts, mut plus) = (String::new(), 0, false);
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '"' | '\'' => {
                let mut lit = String::new();
                let mut closed = false;
                for d in chars.by_ref() {
                    if d == c {
                        closed = true;
                        break;
                    }
                    lit.push(d);
                }
                if !closed {
                    break;
                }
                if parts > 0 && !plus {
                    if parts > 1 {
                        out.push(std::mem::take(&mut sum));
                    }
                    sum.clear();
                    parts = 0;
                }
                sum.push_str(&lit);
                parts += 1;
                plus = false;
            }
            '+' if parts > 0 && !plus => plus = true,
            c if c.is_whitespace() => {}
            _ => {
                if parts > 1 {
                    out.push(std::mem::take(&mut sum));
                }
                sum.clear();
                (parts, plus) = (0, false);
            }
        }
    }
    if parts > 1 {
        out.push(sum);
    }
    out
}

/// 文本里的词（不含舞台定义 `TIME` 展开，供图片/音频元数据复用）。
fn tokens_raw(text: &str, out: &mut BTreeSet<String>) {
    embedded_files(text, out);
    for line in text.lines() {
        for q in ['"', '\''] {
            out.extend(line.split(q).skip(1).step_by(2).filter(|s| !s.is_empty()).map(str::to_owned));
        }
        out.extend(literal_sums(line));
        let sep = |c: char| c.is_whitespace() || matches!(c, '=' | '"' | '\'' | '[' | ']' | '(' | ')' | ',' | ';' | '{' | '}' | '|' | '*' | '<' | '>');
        for t in line.split(sep).filter(|t| !t.is_empty()) {
            out.insert(t.to_owned());
            // `文件:通道`、`别名:文件` 这样的。
            out.extend(t.split(':').filter(|p| !p.is_empty()).map(str::to_owned));
        }
    }
}

/// 文本里的词：引号里的整段、按分隔符切开的、`+` 接起来的字面值、连续文本里嵌入的文件名、舞台定义的 TIME 换成时间段的名字。
fn tokens(text: &str, out: &mut BTreeSet<String>) {
    tokens_raw(text, out);
    // 舞台定义：图片名里的 TIME 换成时间段的名字，两样都在这份文本里。
    let images: Vec<String> = out.iter().filter(|t| t.contains("TIME")).cloned().collect();
    if !images.is_empty() && images.len() < 2000 {
        let words: Vec<String> = out.iter().filter(|t| t.chars().count() <= 8).take(400).cloned().collect();
        for i in &images {
            out.extend(words.iter().map(|w| i.replacen("TIME", w, 1)));
        }
    }
}

/// 封包之外的候选：游戏目录里封包外的文件的字串（[`meta::outside`]），和跨游戏名字池。
#[derive(Debug, Clone, Default)]
pub struct Extra {
    /// 封包外的文件里的文本（exe、DLL 的字串，文本文件的全文）。
    pub outside: String,
    /// 看了几个封包外的文件。
    pub outside_files: usize,
    pub pool: Pool,
}

impl Extra {
    /// 游戏目录 `root`（工作目录 `work` 不算）里封包外的文件，和本地缓存池里的名字池。池读不了的写进 `notes`，照样做。
    pub fn gather(root: &Path, work: &Path, notes: &mut Vec<String>) -> Self {
        let (outside, outside_files) = meta::outside(root, work);
        let pool = match pool::path().and_then(|p| p.map_or_else(|| Ok(Pool::default()), |p| Pool::load(&p))) {
            Ok(p) => p,
            Err(e) => {
                notes.push(format!("{e:#}"));
                Pool::default()
            }
        };
        Self { outside, outside_files, pool }
    }
}

/// 一次恢复的经过：分段重组试了多少组合、哪些组超了上限没做。
#[derive(Debug, Clone, Default)]
pub struct Report {
    pub tried: u128,
    pub skipped: Vec<segments::Skipped>,
}

/// 恢复名字，存进名字缓存（取消了什么都不存）。
pub fn recover<A: std::borrow::Borrow<Archive> + Sync>(archives: &[A], seed: &Names, id: &str, extra: &Extra, task: &Task) -> anyhow::Result<(Names, Report)> {
    let (names, report) = find(archives, seed, extra, task)?;
    if !names.is_empty() {
        names.save(id)?;
    }
    Ok((names, report))
}

/// 一次恢复里试字串的状态：试过的字串、封包里有的目录 / 文件名哈希、封包名、媒体名后缀及预编码 UTF-16LE 后缀表。
struct Hunt {
    tried: HashSet<String>,
    dirs: HashSet<[u8; 8]>,
    files: HashSet<[u8; 32]>,
    arcs: HashSet<String>,
    domain: String,
    domain_u16: Vec<u8>,
    suffixes_u16: Vec<(&'static str, Vec<u8>)>,
    double_suffixes_u16: Vec<(&'static str, Vec<u8>)>,
}

impl Hunt {
    fn new(dirs: HashSet<[u8; 8]>, files: HashSet<[u8; 32]>, arcs: HashSet<String>, domain: String) -> Self {
        let domain_u16 = utf16_bytes(&domain);
        let encode_suffixes = |list: &[&'static str]| -> Vec<(&'static str, Vec<u8>)> {
            list.iter()
                .map(|&suf| {
                    let mut b = utf16_bytes(suf);
                    b.extend_from_slice(&domain_u16);
                    (suf, b)
                })
                .collect()
        };
        let suffixes_u16 = encode_suffixes(&SUFFIXES);
        let double_suffixes_u16 = encode_suffixes(&DOUBLE_SUFFIXES);
        Self { tried: HashSet::new(), dirs, files, arcs, domain, domain_u16, suffixes_u16, double_suffixes_u16 }
    }

    fn done(&self) -> bool {
        self.dirs.is_empty() && self.files.is_empty()
    }

    fn prune(&mut self, names: &Names) {
        self.dirs.retain(|h| !names.dirs.contains_key(h));
        self.files.retain(|h| !names.files.contains_key(h));
    }

    /// 记录一批经哈希校验命中的文件名。
    fn record_files(&mut self, names: &mut Names, hits: impl IntoIterator<Item = String>, from: Source) {
        for name in hits {
            self.files.remove(&file_hash_with(&name, &self.domain));
            _ = names.put_file(name, from);
        }
    }

    /// 记录一批经哈希校验命中的目录名。
    fn record_dirs(&mut self, names: &mut Names, hits: impl IntoIterator<Item = String>, from: Source) {
        for name in hits {
            self.dirs.remove(&directory_hash_with(&name, &self.domain));
            _ = names.put_dir(name, from);
        }
    }

    /// 试一批字串（试过的不再试）的全部候选，哈希匹配的收进 `names` 并立即从待找集合移出（全部认齐提前退出）。
    /// `progress`：每个字串报一步进度（单独一个阶段时）。
    fn try_all(&mut self, names: &mut Names, strings: impl IntoIterator<Item = String>, task: &Task, progress: bool) {
        if self.done() {
            return;
        }
        let mut fresh = Vec::new();
        for s in strings {
            if !self.tried.contains(&s) {
                self.tried.insert(s.clone());
                fresh.push(s);
            }
        }
        if fresh.is_empty() {
            return;
        }
        if progress {
            task.stage(tr!("还原 Hash 名称 · 试字串", "Recovering hash names · strings tried"), fresh.len() as u64);
        }
        let domain = self.domain.as_str();
        let domain_u16 = self.domain_u16.as_slice();
        let suffixes_u16 = self.suffixes_u16.as_slice();
        let double_suffixes_u16 = self.double_suffixes_u16.as_slice();
        let want_dirs = !self.dirs.is_empty();
        let want_files = !self.files.is_empty();
        let mut hits: Vec<(bool, String)> = fresh
            .par_iter()
            .flat_map_iter(|s| {
                let mut hits = Vec::new();
                if task.is_cancelled() {
                    return hits;
                }
                if progress {
                    task.advance(1);
                }
                let mut dir_buf = String::new();
                visit_candidate_parts(s, &self.arcs, want_dirs, want_files, |part| match part {
                    CandidatePart::DirSlash(dir) => {
                        dir_buf.clear();
                        dir_buf.push_str(dir);
                        dir_buf.push('/');
                        if self.dirs.contains(&directory_hash_with(&dir_buf, domain)) {
                            hits.push((true, dir_buf.clone()));
                        }
                    }
                    CandidatePart::Dir(d) => {
                        if self.dirs.contains(&directory_hash_with(d, domain)) {
                            hits.push((true, d.to_owned()));
                        }
                    }
                    CandidatePart::File(f) => {
                        let mut h = FileHasher::new();
                        h.update_str(f);
                        if self.files.contains(&h.finish_with(domain_u16)) {
                            hits.push((false, f.to_owned()));
                        }
                    }
                    CandidatePart::LeafWithSuffixes { leaf, double } => {
                        let mut leaf_h = FileHasher::new();
                        leaf_h.update_str(leaf);
                        if self.files.contains(&leaf_h.clone().finish_with(domain_u16)) {
                            hits.push((false, leaf.to_owned()));
                        }
                        let leaf_sufs = if double { double_suffixes_u16 } else { suffixes_u16 };
                        for (suf, suf_u16) in leaf_sufs {
                            let mut h = leaf_h.clone();
                            h.update_utf16(suf_u16);
                            if self.files.contains(&h.finish_raw()) {
                                hits.push((false, format!("{leaf}{suf}")));
                            }
                        }
                    }
                    CandidatePart::StemWithSuffixes(stem) => {
                        let mut stem_h = FileHasher::new();
                        stem_h.update_str(stem);
                        for (suf, suf_u16) in suffixes_u16 {
                            let mut h = stem_h.clone();
                            h.update_utf16(suf_u16);
                            if self.files.contains(&h.finish_raw()) {
                                hits.push((false, format!("{stem}{suf}")));
                            }
                        }
                    }
                });
                hits
            })
            .collect();
        hits.sort();
        hits.dedup();
        for (dir, name) in hits {
            if dir {
                self.dirs.remove(&directory_hash_with(&name, domain));
                names.put_dir(name, Source::Script);
            } else {
                self.files.remove(&file_hash_with(&name, domain));
                _ = names.put_file(name, Source::Script);
            }
        }
    }
}

/// 名字的主干（去掉目录和从最后一个 `.` 起的扩展名）：文件名也是目录名的候选（一个人的图放在同名的目录里）。
fn stem(name: &str) -> String {
    let leaf = name.rsplit('/').next().unwrap_or(name);
    leaf.rsplit_once('.').map_or(leaf, |x| x.0).to_owned()
}

/// 恢复名字（不存名字缓存）：
/// 1. 先试种子（`/`、`startup.tjs`、`!scnlist.txt`）、封包外的字串和不是哈希的成员名的主干；
/// 2. 每个成员读一遍（按封包、按数据在封包里的位置的先后；按内容头认种类，只读出得了候选的，图、声音只读文字块），
///    每读一批就试这一批的字串，认出的马上算进来；抽出的字串存进字串缓存（[`drawn::Memo`]），下次不用再读；
///    读完后复合多层 KAG 宏模板并代入各处调用；
/// 3. 不动点：新认出文件的 `.sli` / `.asd` 伴随文件、追加封包 ID 后缀（`AppendData`）、脚本后缀字面值（含带扩展名与不带扩展名）、
///    已认出目录的逐级子目录组合、新名字的主干、图层表（`.pbd` / `#layer_type` `.txt`）；随后试跨文件拼接模板，
///    再依次试编号变体、跨游戏名字池、分段重组，哪一步有新的就回到 3。
///
/// 报阶段和进度（`找文件名 · 已读 1 200 / 11 755 · 认出 10 821`、试字串、编号变体、名字池、分段重组），阶段之间和每批之间看取消。
pub fn find<A: std::borrow::Borrow<Archive> + Sync>(archives: &[A], seed: &Names, extra: &Extra, task: &Task) -> anyhow::Result<(Names, Report)> {
    let known = |n: &Names| trf!("已还原 {}", "{} recovered", count(n.len()));
    let arc = |a: usize| archives[a].borrow();
    let mut names = seed.clone();
    let domain = names.domain().to_owned();
    let mut report = Report::default();
    let (mut dirs, mut files) = (HashSet::new(), HashSet::new());
    // 目录 → 里面的文件名（分段重组按目录做）。
    let mut by_dir: HashMap<[u8; 8], HashSet<[u8; 32]>> = HashMap::new();
    for e in archives.iter().flat_map(|a| &a.borrow().entries) {
        for b in &e.bindings {
            dirs.insert(b.directory);
            files.insert(b.file);
            by_dir.entry(b.directory).or_default().insert(b.file);
        }
    }
    // 封包的名字（去掉扩展名、小写）：路径里的第一段是封包时，封包里存的是后面那段。
    let arcs: HashSet<String> = archives.iter().map(|a| a.borrow().name()).map(|n| n.rsplit_once('.').map_or(n.as_str(), |x| x.0).to_lowercase()).collect();
    let append_ids = append_archive_ids(&arcs);
    let root_hash = directory_hash_with("", &domain);
    // 根目录（空串哈希）不需要恢复，移出待找集合以免拖慢目录组合或阻止提前结束。
    dirs.remove(&root_hash);
    let mut hunt = Hunt::new(dirs, files, arcs, domain.clone());
    hunt.prune(&names);

    // 1. 种子、封包外的字串、不是哈希的成员名的主干。
    if !hunt.done() {
        let mut seeds: BTreeSet<String> = ["/", "startup.tjs", "!scnlist.txt"].map(str::to_owned).into();
        tokens(&extra.outside, &mut seeds);
        for e in archives.iter().flat_map(|a| &a.borrow().entries).filter(|e| !e.notice && e.bindings.is_empty()) {
            seeds.insert(stem(&e.name));
        }
        task.check()?;
        hunt.try_all(&mut names, seeds, task, true);
        task.check()?;
    }

    // 2. 每个成员读一遍（全部目标哈希都已认出时直接跳过）。
    let mut tables: Vec<(usize, usize)> = Vec::new();
    let mut raw_patterns: Vec<String> = Vec::new();
    if !hunt.done() {
        let cache = dir()?;
        let mut memos: Vec<drawn::Memo> = (0..archives.len()).map(|a| drawn::Memo::load(arc(a), cache.as_deref())).collect::<anyhow::Result<_>>()?;
        let scan_rank = |name: &str| -> u8 {
            let s = name.rsplit_once('.').map_or(name, |x| x.0).to_ascii_lowercase();
            if s == "data"
                || s.starts_with("scn")
                || s.starts_with("scenario")
                || s.starts_with("script")
                || s.starts_with("system")
                || s.starts_with("patch")
                || s.starts_with("update")
                || s.starts_with("main")
            {
                0
            } else if s.starts_with("voice") || s.starts_with("video") || s.starts_with("movie") || s.starts_with("bgm") || s.starts_with("sound") {
                2
            } else {
                1
            }
        };
        let mut order: Vec<(usize, usize)> = (0..archives.len())
            .flat_map(|a| arc(a).entries.iter().enumerate().filter(|(_, e)| !e.notice && e.size <= 32 << 20).map(move |(i, _)| (a, i)))
            .collect();
        order.sort_by_key(|&(a, i)| (scan_rank(&arc(a).name()), a, arc(a).data_offset(i)));
        task.stage(tr!("还原 Hash 名称 · 扫描封包", "Recovering hash names · scanning"), order.len() as u64);
        task.detail(known(&names));
        let mut prefetch_buf: Vec<Vec<usize>> = (0..archives.len()).map(|_| Vec::new()).collect();
        for batch in order.chunks(1024) {
            task.check()?;
            if hunt.done() {
                break;
            }
            for buf in &mut prefetch_buf {
                buf.clear();
            }
            for &(a, i) in batch {
                if memos[a].get(arc(a), i).is_none() {
                    prefetch_buf[a].push(i);
                }
            }
            for (a, idxs) in prefetch_buf.iter().enumerate() {
                if !idxs.is_empty() {
                    arc(a).prefetch_entries(idxs, 4096);
                }
            }
            let got: Vec<(usize, usize, bool, Option<drawn::Drawn>)> = batch
                .par_iter()
                .map(|&(a, i)| {
                    if task.is_cancelled() {
                        return (a, i, false, None);
                    }
                    task.advance(1);
                    if let Some(d) = memos[a].get(arc(a), i) {
                        return (a, i, false, Some(d.clone()));
                    }
                    // 读不出的成员（Adler-32 不对等）不写入 memos，防止空记录污染缓存。
                    match drawn::draw(arc(a), i) {
                        Ok(d) => (a, i, true, Some(d)),
                        Err(_) => (a, i, false, None),
                    }
                })
                .collect();
            task.check()?;
            let mut strings = Vec::new();
            for (a, i, fresh, d) in got {
                let Some(d) = d else { continue };
                if d.table {
                    tables.push((a, i));
                }
                strings.extend(d.strings.iter().cloned());
                if fresh {
                    memos[a].put(arc(a), i, d);
                }
            }
            let before = names.len();
            hunt.try_all(&mut names, strings, task, false);
            if names.len() != before {
                task.detail(known(&names));
            }
        }
        memos.par_iter().try_for_each(drawn::Memo::save)?;

        // 汇总跨文件拼接模板与引号内短 `_后缀`。
        let mut pat_set = BTreeSet::new();
        for &(a, i) in &order {
            if let Some(d) = memos[a].get(arc(a), i) {
                pat_set.extend(d.patterns.iter().cloned());
            }
        }
        raw_patterns = pat_set.into_iter().collect();

        // KAG 宏参数拼的式子与多级宏链：宏定义和调用可能在不同的剧本里，全部读完再复合代入。
        if !hunt.done() {
            let raw_macros: Vec<String> = order.iter().filter_map(|&(a, i)| memos[a].get(arc(a), i)).flat_map(|d| d.macros.iter().cloned()).collect();
            let (templates, macro_consts) = macros::resolve(&raw_macros);
            if !macro_consts.is_empty() {
                hunt.try_all(&mut names, macro_consts, task, false);
                task.check()?;
            }
            if !templates.is_empty() && !hunt.done() {
                let callers: Vec<(usize, usize)> =
                    order.iter().copied().filter(|&(a, i)| memos[a].get(arc(a), i).is_some_and(|d| macros::mentions(&d.strings, &templates))).collect();
                let expanded: Vec<Vec<String>> = callers
                    .par_iter()
                    .filter_map(|&(a, i)| {
                        if task.is_cancelled() {
                            return None;
                        }
                        // 读不出的同上（第 2 步已经读过一次）。
                        let b = arc(a).read(i).ok()?;
                        let mut local = Vec::new();
                        for t in decodings(&b) {
                            local.extend(macros::expand(&t, &templates));
                        }
                        Some(local)
                    })
                    .collect();
                task.check()?;
                let more: BTreeSet<String> = expanded.into_iter().flatten().collect();
                hunt.try_all(&mut names, more, task, true);
                task.check()?;
            }
        }
    }

    // 3. 不动点。
    let mut numbered_done: HashSet<String> = HashSet::new();
    let mut segments_done: HashMap<[u8; 8], usize> = HashMap::new();
    let mut pool_done = false;
    let mut patterns_done = false;
    let mut append_tried_done = false;
    let mut slash_dirs_done = false;
    let mut stems_done: HashSet<[u8; 32]> = HashSet::new();
    let mut dirs_composed: HashSet<String> = HashSet::new();
    // 图层表 → 上次按什么名字算的图名。
    let mut table_seen: HashMap<(usize, usize), String> = HashMap::new();
    // 脚本里接在存储名后面的字面值（带扩展名如 `_nosp.func`，与引号内不带扩展名短后缀如 `_smp`、`_high`）。
    let tails: Vec<String> = hunt.tried.iter().filter(|s| is_tail(s)).cloned().collect();
    let word_tails: Vec<String> = raw_patterns.iter().filter_map(|s| s.strip_prefix(WORD_TAIL).map(str::to_owned)).collect();
    let (full_ext_patterns, prefix_patterns, stem_patterns) = split_patterns(&raw_patterns);

    while !hunt.done() {
        let before = names.len();
        let mut more: Vec<String> = Vec::new();
        let mut new_files: Vec<String> = Vec::new();
        let mut stems = Vec::new();
        for (h, n) in &names.files {
            if stems_done.insert(*h) {
                new_files.push(n.clone());
                stems.push(stem(n));
            }
        }
        // 音频等文件的 `.sli` 伴随文件（引擎自动在完整文件名后追加 `.sli`，不出现在脚本里）。
        if !hunt.files.is_empty() && !new_files.is_empty() {
            let mut sli_hits = Vec::new();
            for n in &new_files {
                if strip_ext_ignore_ascii_case(n, ".sli").is_some() {
                    continue;
                }
                for c in [format!("{n}.sli"), format!("{n}.sli").to_lowercase()] {
                    if hunt.files.contains(&file_hash_with(&c, &domain)) && !sli_hits.contains(&c) {
                        sli_hits.push(c);
                    }
                }
            }
            hunt.record_files(&mut names, sli_hits, Source::Script);
        }
        // `.asd` 动画的 `@loadcell` 缺省加载 `<主干>_a` 图片（`AnimationLayer.tjs`）；
        // `.pbd` 界面打包图按 `<主干>__pack` 查找（KAGEX `uiloader.tjs`）。
        for n in &new_files {
            if let Some(base) = strip_ext_ignore_ascii_case(n, ".asd") {
                more.push(format!("{base}_a"));
            }
            if let Some(base) = strip_ext_ignore_ascii_case(n, ".pbd") {
                more.push(format!("{base}__pack"));
            }
        }
        // KAGEX `AppendData`（`append_init.tjs::ForeachAppendFileList`）：挂载 `patch_append<id>.xp3` 时派生 `<主干>_<id>.<ext>` 与 `_patch`。
        if !append_ids.is_empty() && !hunt.files.is_empty() {
            let mut app_hits = append_variants(&new_files, &append_ids, &hunt.files, &domain);
            if !append_tried_done {
                append_tried_done = true;
                let ext_tokens: Vec<String> = hunt
                    .tried
                    .iter()
                    .filter(|s| {
                        s.len() <= 64
                            && !s.contains(['/', '\\', ':'])
                            && !s.chars().any(|c| c.is_whitespace() || c.is_control())
                            && s.rsplit_once('.')
                                .is_some_and(|(a, e)| !a.is_empty() && (1..=5).contains(&e.len()) && e.bytes().all(|b| b.is_ascii_alphanumeric()))
                    })
                    .cloned()
                    .collect();
                app_hits.extend(append_variants(&ext_tokens, &append_ids, &hunt.files, &domain));
            }
            hunt.record_files(&mut names, app_hits, Source::Script);
        }
        // 带扩展名的 `_后缀`（如 `_nosp.func`）与引号内不带扩展名的短 `_后缀`（如 `_smp`、`_sel`、`_opt`、`_high`）。
        if !hunt.files.is_empty() && !stems.is_empty() {
            let tail_hits = tailed(&stems, &tails, &hunt.files, &domain);
            hunt.record_files(&mut names, tail_hits, Source::Script);
            if !word_tails.is_empty() {
                let wt_hits = word_tailed(&new_files, &word_tails, &hunt.files, &domain, task);
                hunt.record_files(&mut names, wt_hits, Source::Script);
            }
        }
        // 未恢复目录：按已恢复目录（及首次迭代时脚本里显式以 `/` 结尾的短目录前缀）× 脚本单段词组合子目录（对应 `addAutoPathRecursive`）。
        if !hunt.dirs.is_empty() {
            let mut new_dirs: Vec<String> = names
                .dirs
                .values()
                .map(|d| d.trim_matches('/'))
                .filter(|d| !d.is_empty())
                .map(|d| format!("{d}/"))
                .filter(|d| dirs_composed.insert(d.clone()))
                .collect();
            if !slash_dirs_done {
                slash_dirs_done = true;
                let mut slash_added = 0usize;
                for s in &hunt.tried {
                    if slash_added >= 64 {
                        break;
                    }
                    if let Some(d) = s.strip_suffix('/')
                        && is_dir_seg(d)
                    {
                        let norm = format!("{}/", d.to_lowercase());
                        if dirs_composed.insert(norm.clone()) {
                            new_dirs.push(norm);
                            slash_added += 1;
                        }
                    }
                }
            }
            if !new_dirs.is_empty() {
                let dir_hits = compose_subdirs(&new_dirs, &hunt.tried, &hunt.dirs, &domain, task);
                hunt.record_dirs(&mut names, dir_hits, Source::Script);
            }
        }
        more.extend(stems);
        let todo_tables: Vec<(usize, usize, String)> = tables
            .iter()
            .filter_map(|&(a, i)| {
                let e = arc(a).entries.get(i)?;
                let name = e.bindings.iter().find(|b| names.known(b)).or(e.bindings.first()).map_or_else(|| e.name.clone(), |b| names.resolve(b));
                if table_seen.get(&(a, i)) == Some(&name) || !matches!(crate::game::ext_of(&name).as_str(), "txt" | "pbd") {
                    return None;
                }
                Some((a, i, name))
            })
            .collect();
        if !todo_tables.is_empty() {
            let table_results: Vec<Vec<String>> = todo_tables
                .par_iter()
                .map(|(a, i, name)| {
                    if task.is_cancelled() {
                        return Vec::new();
                    }
                    // 读不出的同上（第 2 步已经读过一次，读得出才会在这里）。
                    arc(*a).read(*i).map(|b| table_names(&b, name)).unwrap_or_default()
                })
                .collect();
            task.check()?;
            for ((a, i, name), found) in todo_tables.into_iter().zip(table_results) {
                more.extend(found);
                table_seen.insert((a, i), name);
            }
        }
        task.check()?;
        hunt.try_all(&mut names, more, task, true);
        task.check()?;
        if names.len() != before {
            continue;
        }
        if hunt.done() {
            break;
        }
        // 跨文件拼接模板（TJS2 `add` 空位、printf `%s` 模板、存储加载脚本的 `前缀_`）：脚本直接引用耗尽后试一遍。
        if !patterns_done && !hunt.files.is_empty() {
            patterns_done = true;
            task.check()?;
            task.stage(tr!("还原 Hash 名称 · 拼接模板", "Recovering hash names · templates"), 0);
            task.detail(known(&names));
            let seen_exts = collect_extensions(&names);
            let pat_hits =
                match_patterns(&full_ext_patterns, &prefix_patterns, &stem_patterns, &word_tails, &hunt.tried, &seen_exts, &hunt.files, &domain, task);
            task.check()?;
            if !pat_hits.is_empty() {
                hunt.record_files(&mut names, pat_hits, Source::Script);
                continue;
            }
        }
        // 数据里找不到了：依次试编号变体、名字池、分段重组；哪一步有新的就回去接着找。
        if !hunt.files.is_empty() {
            task.stage(tr!("编号变体", "Numbered variants"), 0);
            task.detail(known(&names));
            let more = numbered(&names, &hunt.files, &mut numbered_done, task)?;
            if !more.is_empty() {
                hunt.record_files(&mut names, more, Source::Numbered);
                continue;
            }
        }
        if !pool_done && !hunt.done() {
            // 池在这次恢复里不变，试一遍就够。
            pool_done = true;
            task.check()?;
            task.stage(tr!("跨游戏名称池", "Cross-game name pool"), 0);
            task.detail(trf!("名称池 {} 项", "{} pool entries", count(extra.pool.len())));
            let before = names.len();
            for (dir, name) in extra.pool.matches_with_domain(&hunt.dirs, &hunt.files, &domain, task) {
                if dir {
                    hunt.dirs.remove(&directory_hash_with(&name, &domain));
                    names.put_dir(name, Source::Pool);
                } else {
                    hunt.files.remove(&file_hash_with(&name, &domain));
                    names.put_file(name, Source::Pool);
                }
            }
            task.check()?;
            if names.len() != before {
                continue;
            }
        }
        if hunt.files.is_empty() {
            break;
        }
        let dir_name = |d: &[u8; 8]| names.dirs.get(d).cloned().unwrap_or_else(|| if *d == root_hash { String::new() } else { hex(d) });
        task.check()?;
        task.stage(tr!("分段重组", "Recombining segments"), by_dir.len() as u64);
        let more = segments::all_with_domain(&by_dir, &names.files, &domain, dir_name, &mut segments_done, &mut report.tried, &mut report.skipped, task)?;
        if more.is_empty() {
            break;
        }
        hunt.record_files(&mut names, more, Source::Segments);
    }
    task.end_quiet();
    Ok((names, report))
}

/// 从封包主干中提取追加封包的数字编号（如 `patch_append10` → `"10"`、`patch_append1` → `"1"`）。
fn append_archive_ids(arcs: &HashSet<String>) -> Vec<String> {
    let mut ids = BTreeSet::new();
    for a in arcs {
        let trim = a.trim_end_matches(|c: char| c.is_ascii_digit());
        let digits = a.get(trim.len()..).unwrap_or_default();
        if !trim.is_empty() && (1..=4).contains(&digits.len()) {
            ids.insert(digits.to_owned());
        }
    }
    ids.into_iter().collect()
}

/// KAGEX `AppendData` 后缀派生：`<主干>_<id>.<ext>`、`<主干>_<id>_patch.<ext>`（原样和小写）。
fn append_variants(list: &[String], ids: &[String], files: &HashSet<[u8; 32]>, domain: &str) -> Vec<String> {
    if list.is_empty() || ids.is_empty() || files.is_empty() {
        return Vec::new();
    }
    let domain_u16 = utf16_bytes(domain);
    struct IdParts<'a> {
        id: &'a str,
        mid: Vec<u8>,
        patch: Vec<u8>,
        low: Option<(String, Vec<u8>, Vec<u8>)>,
    }
    let id_parts: Vec<IdParts<'_>> = ids
        .iter()
        .map(|id| {
            let id_low = id.to_lowercase();
            let mid = utf16_bytes(&format!("_{id}."));
            let patch = utf16_bytes(&format!("_{id}_patch."));
            let low = (id_low != *id).then(|| {
                let m = utf16_bytes(&format!("_{id_low}."));
                let p = utf16_bytes(&format!("_{id_low}_patch."));
                (id_low, m, p)
            });
            IdParts { id: id.as_str(), mid, patch, low }
        })
        .collect();
    let mut hits: Vec<String> = list
        .par_iter()
        .flat_map_iter(|name| {
            let mut out = Vec::new();
            let leaf = name.rsplit('/').next().unwrap_or(name);
            let Some((s, ext)) = leaf.rsplit_once('.') else { return out };
            if s.is_empty() || ext.is_empty() {
                return out;
            }
            let s_low = s.to_lowercase();
            let s_diff = s_low != s;
            let ext_low = ext.to_lowercase();
            let ext_diff = ext_low != ext;
            let mut h_s = FileHasher::new();
            h_s.update_str(s);
            let h_s_low = s_diff.then(|| {
                let mut h = FileHasher::new();
                h.update_str(&s_low);
                h
            });
            let mut ext_u16 = utf16_bytes(ext);
            ext_u16.extend_from_slice(&domain_u16);
            let ext_low_u16 = ext_diff.then(|| {
                let mut b = utf16_bytes(&ext_low);
                b.extend_from_slice(&domain_u16);
                b
            });
            for p in &id_parts {
                let mut h1 = h_s.clone();
                h1.update_utf16(&p.mid);
                h1.update_utf16(&ext_u16);
                if files.contains(&h1.finish_raw()) {
                    out.push(format!("{s}_{}.{ext}", p.id));
                }
                let mut h2 = h_s.clone();
                h2.update_utf16(&p.patch);
                h2.update_utf16(&ext_u16);
                if files.contains(&h2.finish_raw()) {
                    out.push(format!("{s}_{}_patch.{ext}", p.id));
                }
                if s_diff || ext_diff || p.low.is_some() {
                    let base = h_s_low.as_ref().unwrap_or(&h_s);
                    let (id_l, mid_l, patch_l) = match &p.low {
                        Some((l, m, pt)) => (l.as_str(), m.as_slice(), pt.as_slice()),
                        None => (p.id, p.mid.as_slice(), p.patch.as_slice()),
                    };
                    let ext_l_u16 = ext_low_u16.as_deref().unwrap_or(&ext_u16);
                    let mut h1 = base.clone();
                    h1.update_utf16(mid_l);
                    h1.update_utf16(ext_l_u16);
                    if files.contains(&h1.finish_raw()) {
                        out.push(format!("{s_low}_{id_l}.{ext_low}"));
                    }
                    let mut h2 = base.clone();
                    h2.update_utf16(patch_l);
                    h2.update_utf16(ext_l_u16);
                    if files.contains(&h2.finish_raw()) {
                        out.push(format!("{s_low}_{id_l}_patch.{ext_low}"));
                    }
                }
            }
            out
        })
        .collect();
    hits.sort();
    hits.dedup();
    hits
}

/// 接在名字后面的字面值：`_` 开头、带一个扩展名（`_nosp.func`），中间没有路径、空白、控制字符。
fn is_tail(s: &str) -> bool {
    let Some(body) = s.strip_prefix('_') else { return false };
    let Some((head, ext)) = body.rsplit_once('.') else { return false };
    s.len() <= 64
        && !head.is_empty()
        && (1..=5).contains(&ext.len())
        && ext.bytes().all(|b| b.is_ascii_alphanumeric())
        && !head.chars().any(|c| c.is_whitespace() || c.is_control() || matches!(c, '/' | '\\' | '.' | ':' | '"' | '\''))
}

/// 主干接上字面值（原样、小写）后文件名哈希在封包里的。
fn tailed(stems: &[String], tails: &[String], files: &HashSet<[u8; 32]>, domain: &str) -> Vec<String> {
    if stems.is_empty() || tails.is_empty() || files.is_empty() {
        return Vec::new();
    }
    struct TailParts<'a> {
        orig: &'a str,
        orig_u16: Vec<u8>,
        low: Option<(String, Vec<u8>)>,
    }
    let domain_u16 = utf16_bytes(domain);
    let tails_u16: Vec<TailParts<'_>> = tails
        .iter()
        .map(|t| {
            let mut orig_u16 = utf16_bytes(t);
            orig_u16.extend_from_slice(&domain_u16);
            let t_low = t.to_lowercase();
            let low = (t_low != *t).then(|| {
                let mut ul = utf16_bytes(&t_low);
                ul.extend_from_slice(&domain_u16);
                (t_low, ul)
            });
            TailParts { orig: t.as_str(), orig_u16, low }
        })
        .collect();
    let mut hits: Vec<String> = stems
        .par_iter()
        .flat_map_iter(|s| {
            let mut out = Vec::new();
            let s_low = s.to_lowercase();
            let s_diff = s_low != *s;
            let mut h_orig = FileHasher::new();
            h_orig.update_str(s);
            let h_low = s_diff.then(|| {
                let mut h = FileHasher::new();
                h.update_str(&s_low);
                h
            });
            for tp in &tails_u16 {
                let mut h = h_orig.clone();
                h.update_utf16(&tp.orig_u16);
                if files.contains(&h.finish_raw()) {
                    out.push(format!("{s}{}", tp.orig));
                }
                if s_diff || tp.low.is_some() {
                    let base = h_low.as_ref().unwrap_or(&h_orig);
                    let (tl, tlu16) = match &tp.low {
                        Some((l, b)) => (l.as_str(), b.as_slice()),
                        None => (tp.orig, tp.orig_u16.as_slice()),
                    };
                    let mut h = base.clone();
                    h.update_utf16(tlu16);
                    if files.contains(&h.finish_raw()) {
                        out.push(format!("{s_low}{tl}"));
                    }
                }
            }
            out
        })
        .collect();
    hits.sort();
    hits.dedup();
    hits
}

/// 已认出文件的主干接上脚本引号内不带扩展名的短 `_后缀`（保持原扩展名），文件名哈希在封包里的。
fn word_tailed(new_files: &[String], tails: &[String], files: &HashSet<[u8; 32]>, domain: &str, task: &Task) -> Vec<String> {
    if new_files.is_empty() || tails.is_empty() || files.is_empty() {
        return Vec::new();
    }
    let domain_u16 = utf16_bytes(domain);
    let tails_u16: Vec<(String, Vec<u8>)> = {
        let mut uniq = BTreeSet::new();
        for t in tails {
            uniq.insert(t.clone());
            uniq.insert(t.to_lowercase());
        }
        uniq.into_iter().map(|t| (t.clone(), utf16_bytes(&t))).collect()
    };
    let mut hits: Vec<String> = new_files
        .par_iter()
        .flat_map_iter(|name| {
            let mut out = Vec::new();
            if task.is_cancelled() {
                return out;
            }
            let Some((s, ext)) = name.rsplit_once('.') else { return out };
            if s.is_empty() || ext.is_empty() {
                return out;
            }
            let dot_ext = format!(".{ext}");
            let dot_ext_low = dot_ext.to_lowercase();
            let mut ext_u16 = utf16_bytes(&dot_ext);
            ext_u16.extend_from_slice(&domain_u16);
            let ext_low_u16 = (dot_ext_low != dot_ext).then(|| {
                let mut b = utf16_bytes(&dot_ext_low);
                b.extend_from_slice(&domain_u16);
                b
            });
            let s_low = s.to_lowercase();
            let stems_pair: Vec<(&str, FileHasher)> = if s_low == s {
                let mut h = FileHasher::new();
                h.update_str(s);
                vec![(s, h)]
            } else {
                let (mut h1, mut h2) = (FileHasher::new(), FileHasher::new());
                h1.update_str(s);
                h2.update_str(&s_low);
                vec![(s, h1), (s_low.as_str(), h2)]
            };
            for (st, base_h) in &stems_pair {
                for (t, tu16) in &tails_u16 {
                    let mut ht = base_h.clone();
                    ht.update_utf16(tu16);
                    let mut h1 = ht.clone();
                    h1.update_utf16(&ext_u16);
                    if files.contains(&h1.finish_raw()) {
                        out.push(format!("{st}{t}{dot_ext}"));
                    }
                    if let Some(el) = &ext_low_u16 {
                        ht.update_utf16(el);
                        if files.contains(&ht.finish_raw()) {
                            out.push(format!("{st}{t}{dot_ext_low}"));
                        }
                    }
                }
            }
            out
        })
        .collect();
    hits.sort();
    hits.dedup();
    hits
}

/// 忽略明显是长十六进制/哈希/UUID 的词，避免无意义组合拖慢试探。
fn looks_hex_noise(s: &str) -> bool {
    s.len() >= 12 && s.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-')
}

/// 合法的单段目录名候选：排除路径分隔符、控制符、长十六进制噪声与脚本语法标点。
fn is_dir_seg(s: &str) -> bool {
    (1..=24).contains(&s.len())
        && !looks_hex_noise(s)
        && !s.chars().any(|c| {
            c.is_whitespace()
                || c.is_control()
                || matches!(
                    c,
                    '/' | '\\'
                        | ':'
                        | '"'
                        | '\''
                        | '.'
                        | '['
                        | ']'
                        | '('
                        | ')'
                        | '{'
                        | '}'
                        | '='
                        | '+'
                        | '*'
                        | '?'
                        | '<'
                        | '>'
                        | ';'
                        | ','
                        | '|'
                        | '!'
                        | '@'
                        | '#'
                        | '$'
                        | '%'
                        | '^'
                        | '&'
                        | '~'
                        | '`'
                )
        })
}

/// 已恢复目录 × 脚本单段词组合子目录（匹配未恢复的目录哈希）。
fn compose_subdirs(new_dirs: &[String], tried: &HashSet<String>, dirs: &HashSet<[u8; 8]>, domain: &str, task: &Task) -> Vec<String> {
    if new_dirs.is_empty() || dirs.is_empty() {
        return Vec::new();
    }
    let mut seg_set = BTreeSet::new();
    for s in tried {
        if is_dir_seg(s) {
            seg_set.insert(s.clone());
            seg_set.insert(s.to_lowercase());
        }
    }
    let segs: Vec<String> = seg_set.into_iter().collect();
    let mut hits: Vec<String> = new_dirs
        .par_iter()
        .flat_map_iter(|d| {
            let mut out = Vec::new();
            if task.is_cancelled() {
                return out;
            }
            let mut buf = String::with_capacity(d.len() + 32);
            buf.push_str(d);
            let base_len = buf.len();
            for (i, seg) in segs.iter().enumerate() {
                if i & 1023 == 0 && task.is_cancelled() {
                    break;
                }
                buf.truncate(base_len);
                buf.push_str(seg);
                if dirs.contains(&directory_hash_with(&buf, domain)) {
                    out.push(buf.clone());
                }
                buf.push('/');
                if dirs.contains(&directory_hash_with(&buf, domain)) {
                    out.push(buf.clone());
                }
            }
            out
        })
        .collect();
    hits.sort();
    hits.dedup();
    hits
}

/// 将 `Drawn::patterns` 分成三类：带完整扩展名后缀的 `(前缀, 后缀)`、仅含 `_` 结尾前缀的、仅含非 `_` 主干前缀的。
fn split_patterns(raw: &[String]) -> (Vec<(String, String)>, Vec<String>, Vec<String>) {
    let mut full_ext = BTreeSet::new();
    let mut full_prefixes = HashSet::new();
    let mut prefixes = BTreeSet::new();
    let mut stems = BTreeSet::new();
    for entry in raw {
        if entry.starts_with(WORD_TAIL) {
            continue;
        }
        let Some((p, s)) = entry.split_once(PAT_SEP) else { continue };
        if p.is_empty() && s.is_empty() {
            continue;
        }
        let has_ext = s.rsplit_once('.').is_some_and(|(_, e)| (1..=5).contains(&e.len()) && e.bytes().all(|b| b.is_ascii_alphanumeric()));
        if has_ext {
            full_prefixes.insert(p.to_lowercase());
            full_ext.insert((p.to_owned(), s.to_owned()));
            full_ext.insert((p.to_lowercase(), s.to_lowercase()));
        } else if s.is_empty() && is_prefix_word(p) {
            prefixes.insert(p.to_owned());
            prefixes.insert(p.to_lowercase());
        } else if s.is_empty() && (2..=32).contains(&p.len()) && p.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
            stems.insert(p.to_owned());
            stems.insert(p.to_lowercase());
        }
    }
    prefixes.retain(|p| !full_prefixes.contains(&p.to_lowercase()));
    (full_ext.into_iter().collect(), prefixes.into_iter().collect(), stems.into_iter().collect())
}

/// 收集当前游戏已认出文件用到的扩展名（带 `.`），补充常用脚本/界面扩展名。
fn collect_extensions(names: &Names) -> Vec<String> {
    let mut exts: BTreeSet<String> =
        [".tjs", ".ks", ".pbd", ".pimg", ".ini", ".func", ".csv", ".txt", ".png", ".tlg", ".ogg", ".wav", ".cur"].into_iter().map(str::to_owned).collect();
    for n in names.files.values() {
        if let Some((_, e)) = n.rsplit_once('.')
            && (1..=5).contains(&e.len())
            && e.bytes().all(|b| b.is_ascii_alphanumeric())
        {
            exts.insert(format!(".{}", e.to_lowercase()));
        }
    }
    exts.into_iter().collect()
}

/// 跨文件拼接模板匹配：使用克隆的 [`FileHasher`] 与预编码 UTF-16LE 后缀并行校验。
#[allow(clippy::too_many_arguments)]
fn match_patterns(
    full_ext: &[(String, String)], prefixes: &[String], stems: &[String], word_tails: &[String], tried: &HashSet<String>, seen_exts: &[String],
    files: &HashSet<[u8; 32]>, domain: &str, task: &Task,
) -> Vec<String> {
    if files.is_empty() || task.is_cancelled() {
        return Vec::new();
    }
    let domain_u16 = utf16_bytes(domain);
    // 1. 候选短词表（去重、排除含点/路径/长十六进制噪声）+ 单 ASCII 字符（如 `cursor_%s_hand.cur` 的 `0`/`r`/`l`）。
    let mut word_set = BTreeSet::new();
    for c in ('0'..='9').chain('a'..='z') {
        word_set.insert(c.to_string());
    }
    for s in tried {
        if (1..=24).contains(&s.len())
            && !s.contains(['/', '\\', ':', '"', '\'', '.'])
            && !looks_hex_noise(s)
            && !s.chars().any(|c| c.is_whitespace() || c.is_control())
        {
            word_set.insert(s.clone());
            word_set.insert(s.to_lowercase());
        }
    }
    let words: Vec<(String, Vec<u8>)> = word_set.into_iter().map(|w| (w.clone(), utf16_bytes(&w))).collect();
    let ident_words: Vec<&(String, Vec<u8>)> = words
        .iter()
        .filter(|(w, _)| (2..=16).contains(&w.len()) && w.bytes().all(|b| b.is_ascii_alphanumeric()) && w.bytes().any(|b| b.is_ascii_alphabetic()))
        .collect();

    let mut hits: Vec<String> = Vec::new();

    // A. 带完整扩展名后缀的 `(prefix, suffix)`（如 `("k2compat_", ".tjs")`、`("scnchart_ui", ".tjs")`、`("cursor_", "_hand.cur")`、`("", "mode.csv")`）。
    if !full_ext.is_empty() {
        let found: Vec<String> = full_ext
            .par_iter()
            .flat_map_iter(|(p, s)| {
                let mut out = Vec::new();
                if task.is_cancelled() {
                    return out;
                }
                let mut ph = FileHasher::new();
                ph.update_str(p);
                let mut su16 = utf16_bytes(s);
                su16.extend_from_slice(&domain_u16);
                for (i, (w, wu16)) in words.iter().enumerate() {
                    if i & 511 == 0 && task.is_cancelled() {
                        break;
                    }
                    let mut h = ph.clone();
                    h.update_utf16(wu16);
                    h.update_utf16(&su16);
                    if files.contains(&h.finish_raw()) {
                        out.push(format!("{p}{w}{s}"));
                    }
                }
                out
            })
            .collect();
        hits.extend(found);
    }

    let exts_u16: Vec<(&str, Vec<u8>)> = seen_exts
        .iter()
        .map(|e| {
            let mut b = utf16_bytes(e);
            b.extend_from_slice(&domain_u16);
            (e.as_str(), b)
        })
        .collect();

    // B. 仅含 `_` 结尾前缀的 TJS2 拼接空位（如 `bg_`、`se_`、`extra_`）：`prefix + simple_word + 核心资源扩展名`。
    const CORE_EXTS: [&str; 15] = [".tjs", ".ks", ".pbd", ".pimg", ".ini", ".func", ".csv", ".txt", ".png", ".tlg", ".jpg", ".ogg", ".wav", ".asd", ".scn"];
    let core_exts_u16: Vec<(&str, Vec<u8>)> = exts_u16.iter().filter(|(e, _)| CORE_EXTS.contains(e)).map(|(e, b)| (*e, b.clone())).collect();
    if !prefixes.is_empty() && !task.is_cancelled() {
        let found: Vec<String> = prefixes
            .par_iter()
            .flat_map_iter(|p| {
                let mut out = Vec::new();
                if task.is_cancelled() {
                    return out;
                }
                let mut ph = FileHasher::new();
                ph.update_str(p);
                for (i, (w, wu16)) in ident_words.iter().enumerate() {
                    if i & 255 == 0 && task.is_cancelled() {
                        break;
                    }
                    let mut pw = ph.clone();
                    pw.update_utf16(wu16);
                    for (e, eu16) in &core_exts_u16 {
                        let mut h = pw.clone();
                        h.update_utf16(eu16);
                        if files.contains(&h.finish_raw()) {
                            out.push(format!("{p}{w}{e}"));
                        }
                    }
                }
                out
            })
            .collect();
        hits.extend(found);
    }

    // C. 非 `_` 结尾主干前缀（如 `file_edit`、`file_input`）：`stem + word_tail + ext`。
    if !stems.is_empty() && !word_tails.is_empty() && !task.is_cancelled() {
        let mut wt_set = BTreeSet::new();
        for t in word_tails {
            wt_set.insert(t.clone());
            wt_set.insert(t.to_lowercase());
        }
        let wt_u16: Vec<(String, Vec<u8>)> = wt_set.into_iter().map(|t| (t.clone(), utf16_bytes(&t))).collect();
        let found: Vec<String> = stems
            .par_iter()
            .flat_map_iter(|p| {
                let mut out = Vec::new();
                if task.is_cancelled() {
                    return out;
                }
                let mut ph = FileHasher::new();
                ph.update_str(p);
                for (t, tu16) in &wt_u16 {
                    let mut pt = ph.clone();
                    pt.update_utf16(tu16);
                    for (e, eu16) in &exts_u16 {
                        let mut h = pt.clone();
                        h.update_utf16(eu16);
                        if files.contains(&h.finish_raw()) {
                            out.push(format!("{p}{t}{e}"));
                        }
                    }
                }
                out
            })
            .collect();
        hits.extend(found);
    }

    hits.sort();
    hits.dedup();
    hits
}

/// 编号变体：已认出的文件名里的一段数字（最多 4 位）换成同样宽度的别的数字（`map03.png` → `map04.png`、
/// `kar_0008.ogg` → `kar_0105.ogg`），文件名哈希匹配封包里的才认（哈希是 256 位，匹配就是这个名字，不会认错）。
/// 用在脚本、表、exe 里都没写出名字、而是按编号成套放着的资源上（遮罩、规则图、语音）。`done` 是试过的名字。
fn numbered(names: &Names, files: &HashSet<[u8; 32]>, done: &mut HashSet<String>, task: &Task) -> Result<Vec<String>, vnab_core::task::Cancelled> {
    if files.is_empty() {
        return Ok(Vec::new());
    }
    let domain_u16 = utf16_bytes(names.domain());
    let todo: Vec<&String> = names.files.values().filter(|n| !done.contains(*n)).collect();
    let found: Vec<String> = todo
        .par_iter()
        .flat_map_iter(|name| {
            let mut out = Vec::new();
            if task.is_cancelled() {
                return out;
            }
            let b = name.as_bytes();
            let mut i = 0;
            while i < b.len() {
                if !b[i].is_ascii_digit() {
                    i += 1;
                    continue;
                }
                let start = i;
                while i < b.len() && b[i].is_ascii_digit() {
                    i += 1;
                }
                let width = i - start;
                if width > 4 {
                    continue;
                }
                let (head, tail) = (name.get(..start).unwrap_or_default(), name.get(i..).unwrap_or_default());
                let mut prefix = FileHasher::new();
                prefix.update_str(head);
                let mut tail_u16 = utf16_bytes(tail);
                tail_u16.extend_from_slice(&domain_u16);
                let mut digits_u16 = [0u8; 8];
                let limit = 10usize.pow(u32::try_from(width).unwrap_or(4));
                for v in 0..limit {
                    if v & 255 == 0 && task.is_cancelled() {
                        return out;
                    }
                    let mut x = v;
                    for pos in (0..width).rev() {
                        digits_u16[pos * 2] = b'0' + (x % 10) as u8;
                        digits_u16[pos * 2 + 1] = 0;
                        x /= 10;
                    }
                    let mut h = prefix.clone();
                    h.update_utf16(&digits_u16[..width * 2]);
                    h.update_utf16(&tail_u16);
                    let digest = h.finish_raw();
                    if files.contains(&digest) && !names.files.contains_key(&digest) {
                        out.push(format!("{head}{v:0width$}{tail}"));
                    }
                }
            }
            out
        })
        .collect();
    task.check()?;
    done.extend(todo.into_iter().cloned());
    Ok(found)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hxv4::{directory_hash, file_hash};

    /// 编号变体：同宽度的别的编号，哈希匹配封包里的、还没认出的才要；试过的名字不再试。
    #[test]
    fn numbered_variants_need_a_hash() {
        let mut n = Names::default();
        n.merge(&format!("{}:map03.png", hex(&file_hash("map03.png"))));
        let files: HashSet<[u8; 32]> = ["map03.png", "map04.png", "map100.png", "kar_0105.ogg"].into_iter().map(file_hash).collect();
        let mut done = HashSet::new();
        assert_eq!(numbered(&n, &files, &mut done, &Task::silent()).unwrap(), ["map04.png"]);
        assert!(numbered(&n, &files, &mut done, &Task::silent()).unwrap().is_empty());
    }

    /// 哪部分还是哈希：没在名单里的目录、文件名；没有目录的成员目录不算。
    #[test]
    fn hashed_parts() {
        use crate::xp3::Hashed;
        let b = |d: &str, f: &str| Binding { directory: directory_hash(d), file: file_hash(f), key: 0, open: false };
        let mut n = Names::default();
        assert_eq!(n.hashed(&b("image", "bg.png")), Hashed { dir: true, file: true });
        assert_eq!(n.hashed(&b("", "bg.png")), Hashed { dir: false, file: true });
        n.merge(&format!("{}:image\n{}:bg.png", hex(&directory_hash("image")), hex(&file_hash("bg.png"))));
        assert_eq!(n.hashed(&b("image", "bg.png")), Hashed::default());
        assert_eq!(n.resolve(&b("image", "bg.png")), "image/bg.png");
        assert_eq!(n.hashed(&b("image", "fg.png")), Hashed { dir: false, file: true });
    }

    #[test]
    fn lists_are_verified() {
        let mut n = Names::default();
        let good = format!("{}:startup.tjs\r\n{}:scn/\n", hex(&file_hash("startup.tjs")), hex(&directory_hash("scn/")));
        assert_eq!(n.merge(&good), 2);
        assert_eq!(n.merge(&format!("{}:other.tjs\nnonsense\n12:x\n", hex(&file_hash("startup.tjs")))), 0);
        let b = Binding { directory: directory_hash("scn/"), file: file_hash("startup.tjs"), key: 0, open: false };
        assert_eq!(n.resolve(&b), "scn/startup.tjs");
        let mut m = Names::default();
        m.merge(&n.to_text());
        assert_eq!(m.len(), 2);
        let b = Binding { directory: [0xAB; 8], ..b };
        assert!(n.resolve(&b).starts_with("ABABABAB") && n.known(&b));
    }

    #[test]
    fn candidates_cover_engine_spellings() {
        let mut all = Vec::new();
        let arcs: HashSet<String> = ["evimage".to_owned()].into();
        candidates("file://./Voice\\Mia_001.ogg", &arcs, &mut |d, n| all.push((d, n.to_owned())));
        for want in [(true, "voice/"), (false, "mia_001.ogg"), (false, "Mia_001.ogg.sli"), (false, "mia_001.opus")] {
            assert!(all.contains(&(want.0, want.1.to_owned())), "{want:?}");
        }
        // 第一段是封包的名字：封包里存的是后面那段（小写的也试）。别的第一段不去掉。
        let mut all = Vec::new();
        candidates("EvImage/PG姉/pg110", &arcs, &mut |d, n| all.push((d, n.to_owned())));
        for want in ["evimage/pg姉/pg110/", "PG姉/pg110/", "pg姉/pg110/", "pg姉/"] {
            assert!(all.contains(&(true, want.to_owned())), "{want}");
        }
        assert_eq!(literal_sums(r#"x = "bg" + "01" + '.png'; y = "a" "b"; z = "c" + v + "d""#), ["bg01.png"]);
        let mut all = Vec::new();
        candidates("voice/a/b", &arcs, &mut |d, n| all.push((d, n.to_owned())));
        assert!(!all.contains(&(true, "a/b/".to_owned())));
        // 图层表：和名字无关的字串里标出它是表，图名按表的名字算（`.txt` 才算）。
        let table = "#layer_type\tname\tleft\ttop\twidth\theight\ttype\topacity\tvisible\tlayer_id\n0\tx\t0\t0\t1\t1\t0\t255\t1\t12\n";
        assert!(strings(table.as_bytes()).table);
        assert_eq!(table_names(table.as_bytes(), "fg/chara.txt"), ["chara_12.tlg"]);
        assert!(table_names(table.as_bytes(), "fg/chara.ks").is_empty());
        let mut t = BTreeSet::new();
        tokens("image:\"bg_TIME\", time:[\"昼\",\"夜\"]", &mut t);
        assert!(t.contains("bg_夜"));
        // 大小写不敏感的 `.TXT` 图层表扩展名。
        assert_eq!(table_names(table.as_bytes(), "fg/CHARA.TXT"), ["CHARA_12.tlg"]);
        // 已知单扩展名仅在叶名上补真实双扩展名（.sli / .scn），主干仍补全套；未知后缀名叶名仍补全套。
        assert!(has_known_ext("Mia_001.ogg") && has_known_ext("A.KS") && !has_known_ext("scene.1") && !has_known_ext(".ogg"));
        let mut known = Vec::new();
        candidates("Mia_001.ogg", &arcs, &mut |d, n| known.push((d, n.to_owned())));
        assert!(known.contains(&(false, "Mia_001.ogg.sli".to_owned())));
        assert!(known.contains(&(false, "Mia_001.ogg.scn".to_owned())));
        assert!(!known.contains(&(false, "Mia_001.ogg.png".to_owned())));
        assert!(known.contains(&(false, "Mia_001.png".to_owned())));
        let mut unknown = Vec::new();
        candidates("scene.1", &arcs, &mut |d, n| unknown.push((d, n.to_owned())));
        assert!(unknown.contains(&(false, "scene.1.ks".to_owned())) && unknown.contains(&(false, "scene.ks".to_owned())));
        // 零分配 `append_variants` 与 `tailed` 大小写变体覆盖。
        let app_targets: HashSet<[u8; 32]> = ["Main_10.TJS", "main_10.tjs", "main_10_patch.tjs", "Main_a_patch.tjs"].into_iter().map(file_hash).collect();
        let app_got = append_variants(&["dir/Main.TJS".to_owned()], &["10".to_owned(), "A".to_owned()], &app_targets, DOMAIN);
        assert_eq!(app_got, ["Main_10.TJS", "main_10.tjs", "main_10_patch.tjs"]);
        let tail_targets: HashSet<[u8; 32]> = ["Title_NoSp.Func", "title_nosp.func"].into_iter().map(file_hash).collect();
        let tail_got = tailed(&["Title".to_owned()], &["_NoSp.Func".to_owned()], &tail_targets, DOMAIN);
        assert_eq!(tail_got, ["Title_NoSp.Func", "title_nosp.func"]);
    }

    /// `meta::outside` 规范化排除工作目录；`numbered` / `segments` / `pool` 响应取消；损坏条目读失败不污染 `memos`。
    #[test]
    fn outside_skip_cancel_and_no_memo_pollution() {
        let t = crate::samples::TempDir::new("names-guard");
        let work = t.0.join("workplace");
        std::fs::create_dir_all(&work).unwrap();
        std::fs::write(t.0.join("keep.txt"), "OUTSIDE_TOKEN").unwrap();
        std::fs::write(work.join("skip.txt"), "WORKPLACE_SECRET").unwrap();
        // 用带 `.` 的非规范路径传入 skip，依然必须准确跳过 work。
        let non_canon = t.0.join(".").join("workplace");
        let (text, count) = meta::outside(&t.0, &non_canon);
        assert_eq!(count, 1);
        assert!(text.contains("OUTSIDE_TOKEN") && !text.contains("WORKPLACE_SECRET"), "{text}");

        // 取消传播。
        let cancelled = Task::silent();
        cancelled.cancel();
        let mut n = Names::default();
        n.merge(&format!("{}:bg01.png", hex(&file_hash("bg01.png"))));
        let targets: HashSet<[u8; 32]> = [file_hash("bg02.png")].into();
        let mut done = HashSet::new();
        assert!(numbered(&n, &targets, &mut done, &cancelled).is_err());
        let mut pool = Pool::default();
        pool.add_leaf("bg02.png");
        assert!(pool.matches_with(&HashSet::new(), &targets, &cancelled).is_empty());
        let mut by_dir = HashMap::new();
        by_dir.insert([0u8; 8], targets);
        let (mut seg_done, mut tried, mut skipped) = (HashMap::new(), 0u128, Vec::new());
        assert!(segments::all(&by_dir, &n.files, |_| String::new(), &mut seg_done, &mut tried, &mut skipped, &cancelled).is_err());

        // 损坏条目（Adler-32 不匹配）不会写入 memos 缓存。
        let arc_path = t.0.join("bad.xp3");
        let payload = b"hello world text";
        let files: [(&str, &[u8], bool); 1] = [("a.txt", payload, false)];
        crate::xp3::tests::create(&files, &crate::keys::Scheme::Plain, &arc_path);
        // 篡改数据区字节触发 Adler-32 校验失败。
        let mut raw = std::fs::read(&arc_path).unwrap();
        let pos = raw.windows(payload.len()).position(|w| w == payload).unwrap();
        raw[pos] ^= 0xFF;
        std::fs::write(&arc_path, &raw).unwrap();
        let mut arc = Archive::open(&arc_path, &[]).unwrap();
        arc.entries[0].bindings.push(Binding { directory: directory_hash(""), file: file_hash("a.txt"), key: 0, open: false });
        assert!(drawn::draw(&arc, 0).is_err());
        let cache = t.0.join("cache");
        std::fs::create_dir_all(&cache).unwrap();
        let memo = drawn::Memo::load(&arc, Some(&cache)).unwrap();
        assert!(memo.get(&arc, 0).is_none());
    }

    /// 接在存储名后面的字面值（`v0 + "_nosp.func"`）：只收 `_` 开头、带扩展名的；哈希在封包里的才要。
    #[test]
    fn tails_follow_known_stems() {
        assert!(is_tail("_nosp.func") && is_tail("_a.TLG"));
        assert!(
            ["nosp.func", "_.func", "_nosp", "_a b.func", "_a/b.func", "_a.b.func", "_a.toolong", &format!("_{}.x", "a".repeat(70))]
                .iter()
                .all(|s| !is_tail(s))
        );
        let files: HashSet<[u8; 32]> = ["option_3snd_nosp.func", "title_nosp.func"].into_iter().map(file_hash).collect();
        let stems = ["option_3snd".to_owned(), "Title".to_owned(), "other".to_owned()];
        let mut got = tailed(&stems, &["_nosp.func".to_owned(), "_x.func".to_owned()], &files, DOMAIN);
        got.sort();
        assert_eq!(got, ["option_3snd_nosp.func", "title_nosp.func"]);
    }

    /// KAG 宏里 `&"quest_"+mp.page` 这样的式子，代入别的剧本里的调用 `@screen_main2 page=main2_001`，
    /// 再补引擎的扩展名（`uiload` 的 `.ini`），哈希匹配才认；没有调用的、调用处是 `%` 转交的不出名字。
    #[test]
    fn macro_parameters_name_files() {
        let t = crate::samples::TempDir::new("names-macro");
        let path = t.0.join("data.xp3");
        let def = "[macro name=\"screen_main2\"]\n@screen page=%page storage='&\"quest_\"+mp.page'\n[endmacro]\n";
        let call = "@screen_main2 page=main2_001\n@screen_main2 page=%page\n";
        let probe = "a longer text so that it can be used to choose the filter of the archive ......".as_bytes();
        let files: [(&str, &[u8], bool); 5] =
            [("a.ks", def.as_bytes(), false), ("b.ks", call.as_bytes(), false), ("x", b"incl", false), ("y", b"incl", false), ("p.txt", probe, true)];
        crate::xp3::tests::create(&files, &crate::keys::Scheme::Plain, &path);
        let mut arc = Archive::open(&path, &[crate::keys::Found { scheme: crate::keys::Scheme::Plain, from: String::new() }]).unwrap();
        let bind = |f: &str| vec![Binding { directory: directory_hash(""), file: file_hash(f), key: 0, open: false }];
        arc.entries[2].bindings = bind("quest_main2_001.ini");
        arc.entries[3].bindings = bind("quest_main2_002.ini");
        let (names, _) = find(&[arc], &Names::default(), &Extra::default(), &Task::silent()).unwrap();
        assert_eq!(names.files.get(&file_hash("quest_main2_001.ini")).map(String::as_str), Some("quest_main2_001.ini"));
        assert_eq!(names.file_from.get(&file_hash("quest_main2_001.ini")), Some(&Source::Script));
        // 002 没有调用；编号变体能从 001 推出它（那是另一个来源）。
        assert_ne!(names.file_from.get(&file_hash("quest_main2_002.ini")), Some(&Source::Script));
    }

    /// 通用恢复机制单元测试：子目录组合、`__pack` 去后缀、AppendData ID 后缀、`${...}` 模板、
    /// `sprintf` + `$(#` 拼接、引号内短 `_后缀`、`.asd` 的 `_a`、`.sli` 伴随文件、TJS2 跨文件空位拼接、
    /// 日文嵌入文件名与自定义媒体名（`domain`）。
    #[test]
    fn general_recovery_mechanisms() {
        // 1. 嵌入文件名与 TJS2 串分词。
        let mut t = BTreeSet::new();
        tokens("emotetalk.tjsの機能はVoice.tjs標準機能\nGFX_Texture: 失敗", &mut t);
        assert!(t.contains("emotetalk.tjs") && t.contains("Voice.tjs") && t.contains("GFX_Texture"), "{t:?}");

        // 2. `@"...${...}..."`、`.sprintf`、`$(#` 在单文件内展开。
        let script = r#"
var a = @"精液_${n}";
var b = @"cur_${name}";
setCursor("focus");
var c = ["cursor_%s_hand.cur", "scnsel_page%d", "%smode.csv"];
var d = "after";
function get_br(max, prefix="brand_") { return prefix + $(#'1' + max); }
function get_ti(max, prefix="title_a") { return "%s%03d".sprintf(prefix, max); }
"#;
        let drawn = strings(script.as_bytes());
        for want in ["精液_1", "cur_focus", "cursor_r_hand.cur", "scnsel_page2", "aftermode.csv", "brand_5", "title_a003"] {
            assert!(drawn.strings.iter().any(|s| s == want), "missing {want} in {:?}", drawn.strings);
        }

        // 3. 端到端 Hxv4 恢复（含自定义媒体名 `myhnp`）：覆盖子目录、__pack、AppendData、.sli、.asd _a、TJS2 空位、短 _后缀。
        let domain = "myhnp";
        let fh = |n: &str| file_hash_with(n, domain);
        let dh = |d: &str| directory_hash_with(d, domain);
        let td = crate::samples::TempDir::new("names-general");
        let p_data = td.0.join("data.xp3");
        let p_app = td.0.join("patch_append10.xp3");
        let tjs_k2 = crate::tjs2::assemble(
            ".tjs2 100\n.top @0\nfunction @0 \"require\" args=1 frame=5\n  const %1, \"k2compat_\"\n  cp %2, %-3\n  str %2\n  add %1, %2\n  const %3, \".tjs\"\n  add %1, %3\n  const %4, \"_smp\"\n  ret\n",
        )
        .unwrap();
        let pack_pbd = crate::datapack::Pack {
            header: crate::datapack::Header { big_endian: false, lz4: false, crypt: 0, seed: 0, iv: Vec::new() },
            value: crate::psb::Value::List(vec![crate::psb::Value::Str("extra_after__pack".to_owned())]),
        }
        .build(b"")
        .unwrap();
        let main_ks = b"scenario/ \"transitions\" \"deskinfo\" \"scnchart_ui.tjs\" \"append_setup.tjs\" \"linebreak.asd\" \"bgm01.ogg\"";
        let probe = b"a longer probe text to keep the archive filter unambiguous ..........";
        let data_files: [(&str, &[u8], bool); 11] = [
            ("a.tjs", &tjs_k2, false),
            ("b.ks", main_ks, false),
            ("c.pbd", &pack_pbd, false),
            ("d0", b"x", false),
            ("d1", b"x", false),
            ("d2", b"x", false),
            ("d3", b"x", false),
            ("d4", b"x", false),
            ("d5", b"x", false),
            ("d6", b"x", false),
            ("p.txt", probe, true),
        ];
        let app_files: [(&str, &[u8], bool); 2] = [("a0", b"x", false), ("p.txt", probe, true)];
        let plain = [crate::keys::Found { scheme: crate::keys::Scheme::Plain, from: String::new() }];
        crate::xp3::tests::create(&data_files, &crate::keys::Scheme::Plain, &p_data);
        crate::xp3::tests::create(&app_files, &crate::keys::Scheme::Plain, &p_app);
        let mut a1 = Archive::open(&p_data, &plain).unwrap();
        let mut a2 = Archive::open(&p_app, &plain).unwrap();
        let bind = |d: &str, f: &str| vec![Binding { directory: dh(d), file: fh(f), key: 0, open: false }];
        a1.entries[2].bindings = bind("", "extra_after.pbd");
        a1.entries[3].bindings = bind("scenario/transitions/", "k2compat_deskinfo.tjs");
        a1.entries[4].bindings = bind("", "scnchart_ui.tjs");
        a1.entries[5].bindings = bind("", "scnchart_ui_smp.tjs");
        a1.entries[6].bindings = bind("", "linebreak.asd");
        a1.entries[7].bindings = bind("", "linebreak_a.png");
        a1.entries[8].bindings = bind("", "bgm01.ogg");
        a1.entries[9].bindings = bind("", "bgm01.ogg.sli");
        a2.entries[0].bindings = bind("", "append_setup_10.tjs");

        let (names, _) = find(&[a1, a2], &Names::with_domain(domain), &Extra::default(), &Task::silent()).unwrap();
        assert_eq!(names.dirs.get(&dh("scenario/transitions/")).map(String::as_str), Some("scenario/transitions/"));
        for want in [
            "extra_after.pbd",
            "k2compat_deskinfo.tjs",
            "scnchart_ui.tjs",
            "scnchart_ui_smp.tjs",
            "linebreak.asd",
            "linebreak_a.png",
            "bgm01.ogg",
            "bgm01.ogg.sli",
            "append_setup_10.tjs",
        ] {
            assert_eq!(names.files.get(&fh(want)).map(String::as_str), Some(want), "missing {want}");
        }
    }
}

/// 样本上的核对（`#[ignore]`）：由环境变量 `VNAB_KRKR_SAMPLES` 驱动的名字来源覆盖与打开耗时检查。
#[cfg(test)]
mod sample_tests {
    use super::*;
    use std::collections::BTreeMap;

    use crate::game::Game;

    /// 每个成员按内容头分类，检查各来源字符串提取覆盖情况。
    #[test]
    #[ignore = "需要样本游戏（VNAB_KRKR_SAMPLES）"]
    fn audit_sources() {
        let games = crate::samples::games();
        let root = games.first().expect("VNAB_KRKR_SAMPLES 中没有游戏");
        let work = crate::samples::TempDir::new("names-work");
        let g = Game::open_with(Some(root.clone()), Some(work.0.clone()), false).unwrap();
        let (names, _) = find(&g.archives, &Names::default(), &Extra::default(), &Task::silent()).unwrap();
        let mut rows: BTreeMap<String, (usize, usize, BTreeMap<String, usize>)> = BTreeMap::new();
        for arc in &g.archives {
            for (i, e) in arc.entries.iter().enumerate().filter(|(_, e)| !e.notice) {
                let b = e.bindings.iter().find(|b| names.known(b)).or(e.bindings.first());
                let name = b.map_or_else(|| e.name.clone(), |b| names.resolve(b));
                let known = b.is_none_or(|b| names.known(b));
                let head = arc.peek(i, 64).unwrap();
                let ext = if known { crate::game::ext_of(&name) } else { "?".to_owned() };
                let class = match crate::ops::detect(&head) {
                    crate::ops::Kind::Tjs2 => "TJS2 字节码".to_owned(),
                    crate::ops::Kind::Psb => format!("PSB {}", String::from_utf8_lossy(&head[..3])),
                    crate::ops::Kind::DataPack => "数据包".to_owned(),
                    crate::ops::Kind::Text if head.starts_with(b"\xFE\xFE") => format!("FE FE 文本 .{ext}"),
                    crate::ops::Kind::Text => format!("带 BOM 文本 .{ext}"),
                    crate::ops::Kind::Image(f) => format!("图 {f:?}{}", if head.starts_with(b"TLG0") { " TLG0" } else { "" }),
                    crate::ops::Kind::Other => {
                        let b = if e.size <= 32 << 20 { arc.read(i).unwrap() } else { Vec::new() };
                        if decodings(&b).is_empty() { format!("其他二进制 .{ext}") } else { format!("无记号文本 .{ext}") }
                    }
                    k => format!("{k:?}"),
                };
                let r = rows.entry(class).or_default();
                r.0 += 1;
                let why = if e.size > 32 << 20 {
                    "超过 32 MB".to_owned()
                } else {
                    match drawn::how(&head) {
                        drawn::How::No => "种类不读".to_owned(),
                        _ if drawn::draw(arc, i).unwrap().strings.is_empty() => "没有字串".to_owned(),
                        _ => String::new(),
                    }
                };
                if why.is_empty() {
                    r.1 += 1;
                } else {
                    *r.2.entry(why).or_default() += 1;
                }
            }
        }
        for (class, (n, got, why)) in &rows {
            eprintln!("{class}\t{n}\t{got}\t{why:?}");
        }
        let t = std::time::Instant::now();
        let (text, n) = meta::outside(&g.root, &g.work);
        eprintln!("封包外 {n} 个文件，{} 行，{:?}", text.lines().count(), t.elapsed());
    }

    /// 首次（没有名字缓存）、再次（有缓存）同步打开的用时。缓存与名字池均写入临时目录。
    #[test]
    #[ignore = "需要样本游戏（VNAB_KRKR_SAMPLES）"]
    fn open_timing() {
        for root in crate::samples::games() {
            let dir = crate::samples::TempDir::new("names-timing");
            *TEST_DIR.lock().unwrap() = Some(dir.0.join("krkr_names"));
            let tally = |g: &Game| {
                let ((kf, tf), (kd, td)) = g.names.tally(&g.archives);
                format!("文件 {kf}/{tf}，目录 {kd}/{td}")
            };
            for round in ["首次", "名字缓存删掉后（字串缓存还在）", "再次（有名字缓存）"] {
                if round.starts_with("名字缓存删掉") {
                    for e in std::fs::read_dir(dir.0.join("krkr_names")).unwrap().flatten().filter(|e| e.path().is_file()) {
                        std::fs::remove_file(e.path()).unwrap();
                    }
                }
                let t = std::time::Instant::now();
                let g = crate::browse::KrkrGame::open_task(&root, &Task::silent()).unwrap();
                eprintln!("{} {round}：打开（含同步恢复）{:?}（{}，recovered={}）", root.display(), t.elapsed(), tally(&g.game()), g.game().names_recovered);
            }
            *TEST_DIR.lock().unwrap() = None;
            std::fs::remove_dir_all(&dir.0).ok();
        }
    }
}
