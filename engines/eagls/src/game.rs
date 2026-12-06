//! 游戏目录：找封包、读引擎 exe 和 `EAGLS.INI`、工作目录。游戏目录只读，输出都在工作目录（默认 `<游戏>\workplace`）。

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use rayon::prelude::*;

use crate::crypt::Keys;
use crate::exe::{self, Profile};
use crate::ini::{Category, Ini};
use crate::pak::{self, Archive, Layout};
use crate::text::Codepage;

/// 引擎自己的编码：引擎不调用任何代码页 API，双字节首字节写死成 Shift_JIS 的范围（逆向笔记 F8），
/// 字体 `lfCharSet = SHIFTJIS`，所以原版的脚本、文本都是 cp932。命令行的 `auto`、没设读取编码时就是它。
pub const ENGINE_CODEPAGE: Codepage = Codepage::Cp932;

/// 小写扩展名（不含点）。
pub fn ext_of(name: &str) -> String {
    name.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase()).unwrap_or_default()
}

fn norm_path_key(p: &Path) -> String {
    p.to_string_lossy().replace('/', "\\").to_lowercase()
}

pub fn file_name(p: &Path) -> String {
    p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
}

/// 目录本身和它的一层子目录里（不进以点开头的目录和 `skip`）扩展名是 `ext` 的文件。读不了目录报错。
/// 子目录自己有本引擎的程序（[`vnab_core::engine::own_game`]）的，是另一个游戏，不进去（几作放在一个目录里时不混）。
fn find(root: &Path, ext: &str, skip: Option<&Path>) -> Result<Vec<PathBuf>> {
    let list = |dir: &Path| -> Result<Vec<PathBuf>> {
        let mut out = Vec::new();
        for e in std::fs::read_dir(dir).with_context(|| trf!("无法读取目录 {}", "cannot read the folder {}", dir.display()))? {
            out.push(e.with_context(|| dir.display().to_string())?.path());
        }
        Ok(out)
    };
    let mut out = Vec::new();
    for p in list(root)? {
        if p.is_dir() {
            if file_name(&p).starts_with('.') || skip == Some(p.as_path()) {
                continue;
            }
            let found: Vec<PathBuf> = list(&p)?.into_iter().filter(|f| f.is_file() && ext_of(&file_name(f)) == ext).collect();
            if !found.is_empty() && !vnab_core::engine::own_game(&p, &crate::engine::EaglsEngine)? {
                out.extend(found);
            }
        } else if ext_of(&file_name(&p)) == ext {
            out.push(p);
        }
    }
    out.sort();
    Ok(out)
}

/// 游戏目录里的全部封包（有配对 `.pak` 的 `.idx`）。
pub fn archives(root: &Path, work: Option<&Path>) -> Result<Vec<PathBuf>> {
    Ok(find(root, "idx", work)?.into_iter().filter(|p| pak::pak_of(p).is_some()).collect())
}

/// 一个打开的游戏。
#[derive(Clone)]
pub struct Game {
    pub root: PathBuf,
    pub work: PathBuf,
    pub keys: Keys,
    /// 引擎 exe 里取出的东西（密钥来源、首字节范围、说话人写法）。
    pub profile: Profile,
    pub ini: Ini,
    /// 引擎的三类封包（按 `EAGLS.INI`）：类别、`.idx` 的路径（不一定存在）、散文件目录。
    pub categories: Vec<(Category, PathBuf, PathBuf)>,
    /// 预归一化的封包类别路径键（小写、反斜杠），加速 [`Game::category_of`]。
    category_keys: Vec<(Category, String)>,
    /// 引擎的索引：行布局和行数（游戏里的封包都一样）。
    pub shape: (Layout, usize),
    /// `auto` 的读取编码（第一次用时试出来，见 [`Game::auto_codepage`]）。
    auto: std::sync::Arc<std::sync::OnceLock<std::result::Result<Codepage, String>>>,
}

impl Game {
    /// `root` 为空时用当前目录。`keys` 是命令行给的密钥（不给就从引擎 exe 里取）。
    pub fn open(root: Option<PathBuf>, work: Option<PathBuf>, keys: Option<Keys>) -> Result<Self> {
        let root = match root {
            Some(r) => r,
            None => std::env::current_dir()?,
        };
        let work = work.unwrap_or_else(|| vnab_core::workplace::default_for(&root));
        let all = archives(&root, Some(&work))?;
        if all.is_empty() {
            bail!(
                "{}",
                trf!(
                    "{} 不是 EAGLS 游戏目录（里面和它的子目录里都没有 *.idx + *.pak），用 -g 指定",
                    "{} is not an EAGLS game folder (no *.idx + *.pak in it or its subfolders); use -g",
                    root.display()
                )
            );
        }
        crate::fsx::protect(&root);
        let ini = Ini::load(&root)?;
        let sep = std::path::MAIN_SEPARATOR_STR;
        let categories: Vec<(Category, PathBuf, PathBuf)> = Category::ALL
            .into_iter()
            .map(|c| {
                let (idx, dir) = c.paths(&ini);
                (c, root.join(idx.replace('/', sep)), root.join(dir.replace('/', sep)))
            })
            .collect();
        // exe 里没有原样的密钥串时，试出来的密钥用这两样核对：游戏的封包索引都解得开；脚本封包的第一个成员解得开、标签表对得上、引擎读得懂。
        let idx_bytes: Vec<Vec<u8>> = all.iter().map(|p| std::fs::read(p).with_context(|| p.display().to_string())).collect::<Result<_>>()?;
        let check_index = |k: &[u8]| idx_bytes.iter().all(|b| pak::Index::parse(b, k).is_ok_and(|i| i.entries.first().is_some_and(|e| e.offset == 0)));
        let script_idx = categories.iter().find(|c| c.0 == Category::Script).map(|c| c.1.clone()).filter(|p| p.is_file());
        let check_data = |ik: &[u8], k: &[u8]| {
            let Some(arc) = script_idx.as_ref().and_then(|p| Archive::open(p, ik).ok()) else { return false };
            arc.read(0)
                .ok()
                .and_then(|raw| crate::script::Script::parse(raw, k).ok())
                .is_some_and(|s| s.labels.is_none() && !s.body.is_empty() && s.to_ir_with(ENGINE_CODEPAGE).is_ok())
        };
        let profile = Profile::load(&root, keys, &check_index, &check_data)?;
        // 索引的布局：引擎按 exe 里写死的长度读，一个游戏里的封包都一样。
        let mut shape: Option<((Layout, usize), PathBuf)> = None;
        for p in &all {
            let len = std::fs::metadata(p).with_context(|| p.display().to_string())?.len();
            let s = pak::Index::shape_of(usize::try_from(len)?).with_context(|| p.display().to_string())?;
            match &shape {
                None => shape = Some((s, p.clone())),
                Some((old, first)) if *old != s => bail!(
                    "{}",
                    trf!(
                        "{} 和 {} 的索引长度不同：一个引擎只读一种长度",
                        "{} and {} have different index sizes: an engine reads only one",
                        first.display(),
                        p.display()
                    )
                ),
                _ => {}
            }
        }
        let shape = shape.map(|s| s.0).context("archives")?;
        let category_keys = categories.iter().map(|(c, p, _)| (*c, norm_path_key(p))).collect();
        Ok(Self { root, work, keys: profile.keys.clone(), profile, ini, categories, category_keys, shape, auto: Default::default() })
    }

    fn auto_codepage_cache_key(&self) -> Option<String> {
        let mut stamp = vnab_core::cache::Stamp::new("eagls-auto-codepage", 1);
        stamp.module();
        stamp.path(&self.root);
        stamp.bytes(&self.keys.index);
        stamp.bytes(&self.keys.data);
        stamp.u64(self.exes().len() as u64);
        for e in self.exes() {
            stamp.str(&e.name);
            stamp.u64(u64::from(e.lead_hi));
        }
        if let Some(idx) = self.archive_of(Category::Script) {
            stamp.bool(true);
            if !stamp.file(&idx) {
                return None;
            }
            let pak = pak::pak_of(&idx)?;
            if !stamp.file(&pak) {
                return None;
            }
        } else {
            stamp.bool(false);
        }
        if let Some(dir) = self.loose_dir(Category::Script).filter(|d| d.is_dir()) {
            let mut loose = Vec::new();
            let rd = std::fs::read_dir(&dir).ok()?;
            for entry in rd {
                let p = entry.ok()?.path();
                if p.is_file() && !matches!(ext_of(&file_name(&p)).as_str(), "idx" | "pak") {
                    loose.push(p);
                }
            }
            loose.sort();
            stamp.u64(loose.len() as u64);
            for p in &loose {
                if !stamp.file(p) {
                    return None;
                }
            }
        } else {
            stamp.u64(0);
        }
        Some(stamp.finish_hex())
    }

    /// `auto`（没指定读取编码）时脚本的编码：逐个试 cp932 / gbk / utf-8（[`vnab_core::encoding::probe`]）——全部脚本都要
    /// 严格解得开，而且游戏里有一个引擎 exe 的双字节首字节表正是这种编码的（原版的上限 0xA0 是 cp932，汉化补丁改成 0xFE 的是 gbk），
    /// 它切分这些正文也不会切错；唯一才认（几种解出来完全一样的不用分），否则报错，用 `--encoding` 指定。
    /// 一个游戏试一次，并按脚本与 exe 元数据缓存在本地缓存池。
    pub fn auto_codepage(&self) -> Result<Codepage> {
        const CACHE_NS: vnab_core::cache::Scope<'static> = vnab_core::cache::Scope::engine("eagls", vnab_core::cache::kind::ANALYSIS);
        const CACHE_MAGIC: &[u8; 8] = b"VEGLACP1";
        let r = self.auto.get_or_init(|| {
            let cache_key = self.auto_codepage_cache_key();
            if let Some(k) = cache_key.as_deref()
                && let Some(raw) = vnab_core::cache::read_bytes(CACHE_NS, k, CACHE_MAGIC)
                && let Ok(name) = std::str::from_utf8(&raw)
                && let Ok(cp) = Codepage::parse(name)
            {
                return Ok(cp);
            }
            let sources = crate::port::scripts(self, &vnab_core::Task::silent()).map_err(|e| format!("{e:#}"))?;
            let bodies: Vec<&[u8]> = sources.iter().map(|s| s.script.body.as_slice()).collect();
            // exe 的首字节表就是它的代码页：原版的 81–A0 / E0–FC 是 Shift_JIS（cp932），汉化补丁改成 81–FE 是 GBK；
            // 这样的 exe 还要切分这些正文不出错。
            let fits = |cp: Codepage, hi: u8| matches!((cp, hi), (Codepage::Cp932, 0xA0) | (Codepage::Gbk, 0xFE));
            let check = |cp: Codepage| {
                self.exes()
                    .iter()
                    .filter(|e| fits(cp, e.lead_hi))
                    .any(|e| bodies.par_iter().all(|b| crate::script::engine_misreads(b, cp, &|x| e.lead(x)).is_none()))
            };
            let cp = vnab_core::encoding::probe(&bodies, &[Codepage::Cp932, Codepage::Gbk, Codepage::Utf8], check)
                .map_err(|e| trf!("脚本的编码：{e:#}（用 --encoding 指定）", "script encoding: {e:#} (pass --encoding)"))?;
            // 只有一种解得开时 probe 不核对：这里补上（全是 ASCII 的不用核对，哪种编码都一样）。
            if !check(cp) && !bodies.iter().all(|b| b.is_ascii()) {
                return Err(trf!(
                    "脚本的编码：只有 {} 解得开，但游戏里没有首字节表是这种编码、切分正文不出错的引擎 exe（用 --encoding 指定）",
                    "script encoding: only {} decodes, but no engine exe has a matching lead-byte table that splits the text correctly (pass --encoding)",
                    cp.name()
                ));
            }
            if let Some(k) = cache_key.as_deref() {
                let _ = vnab_core::cache::write_bytes_for(CACHE_NS, k, CACHE_MAGIC, cp.name().as_bytes(), &self.root);
            }
            Ok(cp)
        });
        r.clone().map_err(|e| anyhow::anyhow!(e))
    }

    /// 读取编码：指定了就用它，没指定（`auto`）就试（[`Self::auto_codepage`]）。
    pub fn read_codepage(&self, given: Option<Codepage>) -> Result<Codepage> {
        given.map_or_else(|| self.auto_codepage(), Ok)
    }

    pub fn archives(&self) -> Result<Vec<PathBuf>> {
        archives(&self.root, Some(&self.work))
    }

    pub fn open_archive(&self, idx: &Path) -> Result<Archive> {
        Archive::open(idx, &self.keys.index)
    }

    /// 封包是引擎的哪一类（路径和 `EAGLS.INI` 写的一样，不分大小写）；不是引擎会打开的封包是 `None`。
    pub fn category_of(&self, idx: &Path) -> Option<Category> {
        let want = norm_path_key(idx);
        self.category_keys.iter().find(|(_, p)| *p == want).map(|(c, _)| *c)
    }

    /// 一类的封包（游戏里有的话）。
    pub fn archive_of(&self, c: Category) -> Option<PathBuf> {
        self.categories.iter().find(|(k, _, _)| *k == c).map(|(_, p, _)| p.clone()).filter(|p| p.is_file() && pak::pak_of(p).is_some())
    }

    /// 一类的散文件目录。
    pub fn loose_dir(&self, c: Category) -> Option<PathBuf> {
        self.categories.iter().find(|(k, _, _)| *k == c).map(|(_, _, d)| d.clone())
    }

    /// 游戏里的引擎 exe。
    pub fn exes(&self) -> &[exe::Exe] {
        &self.profile.exes
    }

    /// 按索引规格与主程序特征判定的引擎世代（`old` / `g2/g3` / `g1`）。
    pub fn generation(&self) -> Option<&'static str> {
        match self.shape {
            (Layout::Short, _) => Some("old"),
            (Layout::Long, cap) if cap == 20000 || self.profile.comma_speaker => Some("g1"),
            (Layout::Long, 10000) => Some("g2/g3"),
            _ => None,
        }
    }

    /// 工作目录里的一个位置（路径只从 [`vnab_core::workplace`] 取）。
    pub fn at(&self, d: vnab_core::workplace::Dir) -> PathBuf {
        d.under(&self.work)
    }

    /// 输入里写的封包：空 = 全部；否则是封包名（`SCPACK`、`SCPACK.idx`，不分大小写）或 `.idx` 的路径。
    /// 名字匹配几个封包时报错（要写路径）。
    pub fn pick(&self, names: &[String]) -> Result<Vec<PathBuf>> {
        let all = self.archives()?;
        if names.is_empty() {
            return Ok(all);
        }
        names
            .iter()
            .map(|n| {
                let p = Path::new(n);
                if p.is_file() {
                    return Ok(p.to_path_buf());
                }
                let want = n.to_lowercase();
                let want = want.strip_suffix(".idx").or_else(|| want.strip_suffix(".pak")).unwrap_or(&want).to_owned();
                let hits: Vec<&PathBuf> = all.iter().filter(|a| a.file_stem().is_some_and(|s| s.to_string_lossy().to_lowercase() == want)).collect();
                match hits.as_slice() {
                    [one] => Ok((*one).clone()),
                    [] => bail!("{}", trf!("游戏里没有封包 {n}", "no archive named {n} in the game")),
                    many => bail!("{}", trf!("{n} 匹配了 {} 个封包，写 .idx 的路径", "{n} matches {} archives; give the .idx path", many.len())),
                }
            })
            .collect()
    }
}

/// 封包名去掉扩展名（工作目录里的子目录名）。
pub fn stem(idx: &Path) -> String {
    idx.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default()
}

/// 游戏分析里的一行：标签、值、依据（来源与计算公式，显示成 `— 依据：…`）。
pub struct Fact {
    pub label: String,
    pub value: String,
    pub note: String,
}

/// 游戏目录的引擎分析（`info` 的键值块和资源浏览器的控制台共用）：引擎 exe、两个密钥与来源、
/// 脚本 / 图片的加密方式。每个封包的情况另见 [`archive_facts`]（`info` 里写成“读取”组的表）。
pub fn analyze(game: &Game) -> Vec<Fact> {
    let mut out: Vec<Fact> = Vec::new();
    let mut put = |label: &str, value: String, note: String| out.push(Fact { label: label.to_owned(), value, note });
    for e in game.exes() {
        put(
            tr!("引擎 exe", "Engine exe"),
            e.name.clone(),
            trf!(
                "双字节首字节 81–{:02X}，E0–FC，{}",
                "lead bytes 81–{:02X}, E0–FC, {}",
                e.lead_hi,
                if e.comma_speaker {
                    tr!("说话人行的名字后可带 ,数 — g1", "speaker names may carry ,number — g1")
                } else {
                    tr!("说话人行的名字到 = 为止", "speaker names end at =")
                }
            ),
        );
    }
    let quoted = |k: &[u8]| format!("\"{}\"", String::from_utf8_lossy(k));
    put(
        tr!("索引密钥", "Index key"),
        quoted(&game.keys.index),
        trf!(
            "{}，idx 除末 4 字节外每个字节 ^= key[rand() % len]，rand 是 MSVC 的 seed × 214013 + 2531011，取 >> 16 & 0x7FFF，种子 = 末 4 字节",
            "{}, every idx byte except the last 4: ^= key[rand() % len], MSVC rand: seed × 214013 + 2531011, >> 16 & 0x7FFF, seed = last 4 bytes",
            game.profile.key_source.describe()
        ),
    );
    put(tr!("数据密钥", "Data key"), quoted(&game.keys.data), game.profile.key_source.describe());
    put(
        tr!("脚本", "Scripts"),
        trf!("不加密的标签表 {} 字节 + 正文", "{}-byte plain label table + body", crate::script::HEADER),
        tr!(
            "正文每隔一个字节，即第 0，2，4……个 ^= 数据密钥[rand() % len]，MSVC rand，种子 = 文件最后一个字节按有符号数扩展",
            "every other body byte, 0, 2, 4, ...: ^= data key[rand() % len], MSVC rand, seed = last byte of the file, sign-extended"
        )
        .to_owned(),
    );
    put(
        tr!("GR 图片", "GR images"),
        tr!("LZSS 压缩的 BMP", "LZSS-compressed BMP").to_owned(),
        trf!(
            "开头最多 0x{:X} 字节 ^= 数据密钥[lehmer() % len]，Lehmer 乘数 48271，模 2³¹−1，取高 8 位，种子 = 文件最后一个字节 ^ 123459876",
            "the first 0x{:X} bytes at most: ^= data key[lehmer() % len], Lehmer multiplier 48271, modulus 2³¹−1, top 8 bits, seed = last byte of the file ^ 123459876",
            crate::gr::CRYPT_SPAN
        ),
    );
    out
}

/// 判断单个封包成员的压缩算法名称（供 `pak list` 压缩列展示）。
#[must_use]
pub fn member_compression_label(category: Option<Category>, name: &str) -> &'static str {
    if matches!(crate::classes::Class::of(category, name), crate::classes::Class::Gr) { "LZSS" } else { tr!("无", "None") }
}

/// 判断单个封包成员的加密算法名称（供 `pak list` 加密列展示）。
#[must_use]
pub fn member_encryption_label(category: Option<Category>, name: &str) -> &'static str {
    match crate::classes::Class::of(category, name) {
        crate::classes::Class::Gr => "Lehmer XOR",
        crate::classes::Class::Script => tr!("CRand 隔字节 XOR", "CRand even-byte XOR"),
        _ => tr!("无", "None"),
    }
}

/// 概括封包内成员的压缩算法（供概览与 `info` 封包表压缩列展示）。
#[must_use]
pub fn archive_compression_summary(category: Option<Category>, index: &pak::Index) -> &'static str {
    if index.entries.iter().any(|e| matches!(crate::classes::Class::of(category, &e.name), crate::classes::Class::Gr)) { "LZSS" } else { tr!("无", "None") }
}

/// 概括封包内成员的加密算法（供概览与 `info` 封包表加密列展示）。
#[must_use]
pub fn archive_encryption_summary(category: Option<Category>, index: &pak::Index) -> &'static str {
    if category == Some(Category::Cg) && index.entries.iter().any(|e| matches!(crate::classes::Class::of(category, &e.name), crate::classes::Class::Gr)) {
        "Lehmer XOR"
    } else if category == Some(Category::Script) && !index.entries.is_empty() {
        tr!("CRand 隔字节 XOR", "CRand even-byte XOR")
    } else {
        tr!("仅索引 CRand", "Index CRand only")
    }
}

/// 紧凑展示密钥字符串（超过 16 字符截断为前 4 + `…` + 后 3）。
#[must_use]
pub fn short_key_preview(bytes: &[u8]) -> String {
    let s = String::from_utf8_lossy(bytes);
    let chars: Vec<char> = s.chars().collect();
    if chars.len() <= 16 {
        format!("\"{s}\"")
    } else {
        let head: String = chars[..4].iter().collect();
        let tail: String = chars[chars.len() - 3..].iter().collect();
        format!("\"{head}…{tail}\"")
    }
}

/// 格式化主程序与双字节首字节范围摘要。
#[must_use]
pub fn exe_summary_text(game: &Game) -> String {
    let exes = game.exes();
    if exes.is_empty() {
        return String::new();
    }
    let first_hi = exes[0].lead_hi;
    if exes.iter().all(|e| e.lead_hi == first_hi) {
        let names: Vec<&str> = exes.iter().map(|e| e.name.as_str()).collect();
        trf!("{}（首字节 81–{:02X} / E0–FC）", "{} (lead 81–{:02X} / E0–FC)", names.join(" · "), first_hi)
    } else {
        exes.iter().map(|e| format!("{} (81–{:02X})", e.name, e.lead_hi)).collect::<Vec<_>>().join(" · ")
    }
}

/// 格式化索引密钥与数据密钥摘要（单行不折行）。
#[must_use]
pub fn keys_summary_text(game: &Game) -> String {
    let source = match &game.profile.key_source {
        crate::exe::KeySource::Exe(list) => list.join(" · "),
        crate::exe::KeySource::Found(list) => trf!("自 {} 反推", "recovered from {}", list.join(" · ")),
        crate::exe::KeySource::Given => tr!("手动指定", "given").to_owned(),
    };
    let idx = short_key_preview(&game.keys.index);
    let dat = short_key_preview(&game.keys.data);
    let is_default = game.keys.index == crate::exe::INDEX_KEY && game.keys.data == crate::exe::DATA_KEY;
    if is_default {
        trf!("标准密钥（索引 {idx} · 数据 {dat}，{source}）", "Standard keys (index {idx} · data {dat}, {source})")
    } else {
        trf!("自定义密钥（索引 {idx} · 数据 {dat}，{source}）", "Custom keys (index {idx} · data {dat}, {source})")
    }
}

/// 单行算法摘要（索引 / 脚本 / 图片）。
#[must_use]
pub fn algo_summary_text() -> &'static str {
    tr!("索引 MSVC CRand XOR · 脚本 隔字节 CRand XOR · 图片 LZSS + Lehmer XOR", "Index MSVC CRand XOR · Script even-byte CRand XOR · Image LZSS + Lehmer XOR")
}

/// 封包的类别（按 `EAGLS.INI`）。
pub fn category_name(c: Option<Category>) -> &'static str {
    match c {
        Some(Category::Script) => tr!("脚本", "scripts"),
        Some(Category::Cg) => tr!("图片", "images"),
        Some(Category::Wave) => tr!("声音", "sounds"),
        None => tr!("引擎不打开", "not opened"),
    }
}

/// 索引行的写法和种子从哪来（`info`、资源浏览器的依据）。
pub fn layout_note(layout: Layout) -> String {
    let (name, word) = (layout.name_len(), (layout.row() - layout.name_len()) / 2);
    trf!(
        "行 = 名字[{name}] + u{} 偏移 + u{} 长度，成员位置 = 偏移 − 0x{:X}，行数是引擎按 idx 长度写死的，种子 = idx 末 4 字节",
        "row = name[{name}] + u{} offset + u{} size, member position = offset − 0x{:X}, the row count is fixed by the engine from the idx size, seed = last 4 bytes of the idx",
        word * 8,
        word * 8,
        pak::BASE
    )
}

/// 每个封包一行（资源浏览器打开游戏时的控制台用；`info` 写成表）：类别、布局、容量、成员数、种子。打不开的写出原因。
pub fn archive_facts(game: &Game) -> Vec<Fact> {
    archive_facts_with(game, |p| game.open_archive(p), |a| (&a.index, &a.pak_path))
}

/// 同 [`archive_facts`]，允许调用方提供已缓存的封包打开函数（复用 RAM 与磁盘缓存）。
pub fn archive_facts_with<T>(game: &Game, open: impl Fn(&Path) -> Result<T>, view: impl Fn(&T) -> (&pak::Index, &Path)) -> Vec<Fact> {
    let mut out: Vec<Fact> = Vec::new();
    let list = match game.archives() {
        Ok(l) => l,
        Err(e) => {
            out.push(Fact { label: tr!("封包", "Archives").to_owned(), value: trf!("列不出来：{e:#}", "cannot list: {e:#}"), note: String::new() });
            return out;
        }
    };
    for p in list {
        let label = p.strip_prefix(&game.root).unwrap_or(&p).to_string_lossy().replace('\\', "/");
        let category = category_name(game.category_of(&p));
        let (value, note) = match open(&p) {
            Ok(arc) => {
                let (index, pak_path) = view(&arc);
                let layout = index.layout;
                let cap = index.capacity();
                let mems = index.entries.len();
                let mut value = tr!(
                    format!(
                        "{category}，{}，容量 {} 行，{} 个成员，种子 0x{:08X}",
                        layout.label(),
                        vnab_core::log::count(cap),
                        vnab_core::log::count(mems),
                        index.seed
                    ),
                    format!(
                        "{category}, {}, {} {}, {} {}, seed 0x{:08X}",
                        layout.label(),
                        vnab_core::log::count(cap),
                        vnab_core::log::noun(cap, "rows"),
                        vnab_core::log::count(mems),
                        vnab_core::log::noun(mems, "members"),
                        index.seed
                    )
                );
                match std::fs::metadata(pak_path) {
                    Ok(m) if index.missing(m.len()) > 0 => {
                        let miss = index.missing(m.len());
                        value += &tr!(
                            format!("，.pak 不完整：{} 个成员超出文件末尾", vnab_core::log::count(miss)),
                            format!(
                                ", incomplete .pak: {} {} {} past the end of the file",
                                vnab_core::log::count(miss),
                                vnab_core::log::noun(miss, "members"),
                                vnab_core::log::verb(miss, "lies", "lie")
                            )
                        )
                    }
                    Ok(_) => {}
                    Err(e) => value += &trf!("，无法读取 .pak：{e}", ", cannot read the .pak: {e}"),
                }
                (value, layout_note(layout))
            }
            Err(e) => (trf!("无法打开：{e:#}", "cannot open: {e:#}"), String::new()),
        };
        out.push(Fact { label, value, note });
    }
    out
}

#[cfg(test)]
mod tests {
    /// `auto` 的编码：原版 exe（首字节上限 0xA0）配 cp932 的脚本试出 cp932；只有汉化补丁 exe（0xFE）配 GBK 的脚本试出 gbk；
    /// 两种 exe 都在、正文又两种都切得对时报错。
    #[test]
    fn auto_codepage_follows_the_exe() {
        let t = crate::browse::tests::make_game("auto-cp");
        let g = super::Game::open(Some(t.0.clone()), None, None).unwrap();
        assert_eq!(g.auto_codepage().unwrap(), super::Codepage::Cp932);
        // 换成 GBK 的脚本（挑一个 GBK 字节 cp932 解不开的字）、只留补丁 exe。
        let keys = crate::crypt::Keys::default();
        let gbk = |c: char| crate::text::encode(&c.to_string(), super::Codepage::Gbk).unwrap();
        let odd = ('\u{4E00}'..='\u{9FA5}').find(|c| !vnab_core::encoding::clean(&gbk(*c), super::Codepage::Cp932)).unwrap();
        let body = crate::text::encode(&format!("$a\n&1\"这个{odd}\"\r\n"), super::Codepage::Gbk).unwrap();
        let s = crate::script::Script { body, tail: [0, 1], labels: None }.build(&keys.data).unwrap();
        let u = crate::samples::TempDir::new("auto-gbk");
        std::fs::create_dir_all(&u.0).unwrap();
        crate::pak::create(&[("a.dat".into(), s)], crate::pak::Layout::Long, 10000, 1, &u.0.join("Script").join("SCPACK.idx"), &keys.index).unwrap();
        std::fs::write(u.0.join("g.exe"), crate::exe::fake(0xFE, false)).unwrap();
        let g = super::Game::open(Some(u.0.clone()), None, None).unwrap();
        assert_eq!(g.auto_codepage().unwrap(), super::Codepage::Gbk);
        std::fs::write(u.0.join("g.exe"), crate::exe::fake(0xA0, false)).unwrap();
        let g = super::Game::open(Some(u.0.clone()), None, None).unwrap();
        assert!(g.auto_codepage().is_err(), "原版 exe 读 GBK 会切错，cp932 又解不开");
    }

    /// 样本：每个游戏的 `auto` 都试得出（打印结果）。
    #[test]
    #[ignore = "需要样本游戏"]
    fn samples_auto_codepage() {
        for root in crate::samples::games() {
            let g = super::Game::open(Some(root.clone()), None, None).unwrap();
            match g.auto_codepage() {
                Ok(cp) => println!("{}: {}", root.display(), cp.name()),
                Err(e) => println!("{}: {e:#}", root.display()),
            }
        }
    }

    /// 一层子目录里的封包算进来；子目录自己有引擎 exe 的是另一个游戏，不算（几作放在一个目录里时不混）。
    #[test]
    fn archives_skip_sub_folders_that_are_games() {
        let d = std::env::temp_dir().join(format!("vnab-eagls-subgame-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        for p in ["A.idx", "A.pak", "sub/B.idx", "sub/B.pak", "other/C.idx", "other/C.pak"] {
            let p = d.join(p);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, b"x").unwrap();
        }
        let mut pe = vec![0u8; 0x80];
        pe[..2].copy_from_slice(b"MZ");
        pe[0x3C..0x40].copy_from_slice(&0x40u32.to_le_bytes());
        pe[0x40..0x44].copy_from_slice(b"PE\0\0");
        pe[0x46..0x48].copy_from_slice(&1u16.to_le_bytes());
        let marker = crate::exe::MARKERS.join(&b' ');
        pe[0x68..0x6C].copy_from_slice(&u32::try_from(marker.len()).unwrap().to_le_bytes());
        pe[0x6C..0x70].copy_from_slice(&0x80u32.to_le_bytes());
        pe.extend(marker);
        std::fs::write(d.join("other").join("game.exe"), pe).unwrap();
        assert_eq!(super::archives(&d, None).unwrap(), [d.join("A.idx"), d.join("sub").join("B.idx")]);
        std::fs::remove_dir_all(&d).unwrap();
    }
}
