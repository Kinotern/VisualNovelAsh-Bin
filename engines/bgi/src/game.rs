//! BGI / Ethornell 游戏目录模型：封包发现、成员分类、元数据与 CG 鉴赏提取。

use std::collections::hash_map::Entry as MapEntry;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, Result, bail};
use rayon::prelude::*;
use vnab_core::browse::Media;
use vnab_core::cache::{self, Stamp};
use vnab_core::encoding::Codepage;
use vnab_core::pe::PeImage;

use crate::arc::{self, Archive};
use crate::audio;
use crate::bm;
use crate::codec::{Wrapper, is_wrapped_head, peek_unwrapped_head_64, unwrap_layer};
use crate::data::{self, DataKind};
use crate::images::{self, ImageKind};
use crate::script::{self, ScriptKind, bp, v1};

const INDEX_CACHE_SCOPE: cache::Scope<'static> = cache::Scope::engine("bgi", cache::kind::INDEX);
const INDEX_CACHE_MAGIC: &[u8; 16] = b"VNAB_BGI_IDX002\0";

/// 封包成员（或散文件）的内容种类。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MemberKind {
    Image(ImageKind),
    BmMovie,
    Audio,
    Video,
    Script(ScriptKind),
    Data(DataKind),
    Binary,
}

impl MemberKind {
    #[must_use]
    pub const fn media(self) -> Media {
        match self {
            Self::Image(_) | Self::BmMovie => Media::Image,
            Self::Audio => Media::Audio,
            Self::Video => Media::Video,
            Self::Script(_) => Media::Script,
            Self::Data(_) => Media::Data,
            Self::Binary => Media::Binary,
        }
    }

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Image(k) => k.label(),
            Self::BmMovie => "BF_Movie",
            Self::Audio => "BW / Audio",
            Self::Video => "Video",
            Self::Script(k) => k.label(),
            Self::Data(k) => k.label(),
            Self::Binary => "Binary",
        }
    }
}

/// 快速识别成员类型（支持层叠 DSC / BSE / SDC 封装；对未封装项零解压）。
#[must_use]
pub fn classify_member(name: &str, raw: &[u8]) -> (MemberKind, bool) {
    if !is_wrapped_head(raw) {
        return (classify_unwrapped(name, raw), false);
    }
    match unwrap_layer(raw) {
        Ok((inner, wrap)) => (classify_unwrapped(name, &inner), !wrap.is_none()),
        Err(_) => (MemberKind::Binary, true),
    }
}

/// 根据头部快速判定成员媒体大类：会自动剥离 DSC / BSE / SDC 封装层并识别真实格式，不依赖封包名猜测。
#[must_use]
pub fn quick_media(_archive_key: &str, name: &str, raw_or_head: &[u8], full_size: usize) -> Media {
    if is_wrapped_head(raw_or_head) {
        let (buf, n, s) = peek_unwrapped_head_64(raw_or_head);
        return quick_media_unwrapped(name, &buf[..n], s);
    }
    let take = raw_or_head.len().min(512);
    quick_media_unwrapped(name, &raw_or_head[..take], full_size.max(raw_or_head.len()))
}

#[must_use]
pub(crate) fn quick_media_unwrapped(name: &str, head: &[u8], size: usize) -> Media {
    if is_unwrapped_image_head(head, size) {
        return Media::Image;
    }
    let low_name = name.to_ascii_lowercase();
    if head.starts_with(b"OggS") && vnab_core::media::is_ogg_video(head) {
        return Media::Video;
    }
    if (size >= 64 && matches!(head.get(4..8), Some(b"bw  " | b"hw  ")))
        || (head.starts_with(b"OggS") && !vnab_core::media::is_ogg_video(head))
        || (head.len() >= 12 && &head[..4] == b"RIFF" && &head[8..12] == b"WAVE")
    {
        return Media::Audio;
    }
    if head.len() >= 12 && &head[4..8] == b"ftyp" {
        return Media::Video;
    }
    if head.starts_with(v1::V1_MAGIC) || bp::is_bp(head) {
        return Media::Script;
    }
    if head.starts_with(data::GDB_MAGIC)
        || data::is_bwef_head(head, size)
        || (size >= 64 && (head.starts_with(data::ANMSET_MAGIC) || head.starts_with(data::ANMDEF_MAGIC)))
    {
        return Media::Data;
    }
    if is_video_ext(&low_name) {
        return Media::Video;
    }
    if low_name.ends_with("._bp") || low_name.ends_with("._bs") {
        return Media::Script;
    }
    if low_name.ends_with("._bsi") || low_name.ends_with(".bsi") {
        return Media::Data;
    }
    if low_name.ends_with(".sud") && size >= 0xC20 && data::is_valid_sud_head(head) {
        return Media::Data;
    }
    let stem = low_name.rsplit(['/', '\\']).next().unwrap_or(&low_name).split('.').next().unwrap_or("");
    if size >= 4 && head.len() >= 4 {
        let count = u32::from_le_bytes([head[0], head[1], head[2], head[3]]) as usize;
        if stem == "scenariodb" && count > 0 && (size == 4 + count.saturating_mul(64) || size == 4 + count.saturating_mul(128)) {
            return Media::Data;
        }
        if stem == "stringsdb" && count > 0 && size == 4 + count.saturating_mul(32) {
            return Media::Data;
        }
    }
    Media::Binary
}

#[must_use]
pub(crate) fn is_unwrapped_image_head(head: &[u8], full_size: usize) -> bool {
    if head.starts_with(images::CBG_MAGIC)
        || head.starts_with(images::CBG_MT_MAGIC)
        || head.starts_with(b"\x89PNG\r\n\x1a\n")
        || (full_size >= 54 && head.starts_with(b"BM"))
        || (head.len() >= 8 && head.starts_with(bm::BM_MAGIC))
    {
        return true;
    }
    if full_size >= 16 && head.len() >= 16 {
        let w = u16::from_le_bytes([head[0], head[1]]) as usize;
        let h = u16::from_le_bytes([head[2], head[3]]) as usize;
        let bpp = u16::from_le_bytes([head[4], head[5]]);
        let fl = u16::from_le_bytes([head[6], head[7]]);
        if w > 0 && h > 0 && matches!(bpp, 8 | 24 | 32) && fl <= 1 && full_size == 16 + w * h * usize::from(bpp / 8) {
            return true;
        }
    }
    false
}

fn media_to_tag(m: Media) -> u8 {
    match m {
        Media::Binary => 0,
        Media::Image => 1,
        Media::Audio => 2,
        Media::Video => 3,
        Media::Script => 4,
        Media::Data => 5,
        Media::Text => 6,
        Media::Unknown => 7,
    }
}

fn tag_to_media(tag: u8) -> Media {
    match tag {
        1 => Media::Image,
        2 => Media::Audio,
        3 => Media::Video,
        4 => Media::Script,
        5 => Media::Data,
        6 => Media::Text,
        7 => Media::Unknown,
        _ => Media::Binary,
    }
}

fn archive_media_cache_key(arc: &Archive) -> String {
    let mut stamp = Stamp::for_scope(INDEX_CACHE_SCOPE, 3);
    stamp.file(&arc.path);
    stamp.u64(arc.entries.len() as u64);
    stamp.finish_hex()
}

pub(crate) fn read_cached_archive_media(arc: &Archive) -> Option<Vec<Media>> {
    let key = archive_media_cache_key(arc);
    let cached = cache::read_bytes(INDEX_CACHE_SCOPE, &key, INDEX_CACHE_MAGIC)?;
    if cached.len() < 4 {
        return None;
    }
    let count = u32::from_le_bytes([cached[0], cached[1], cached[2], cached[3]]) as usize;
    if count == arc.entries.len() && cached.len() == 4 + count {
        return Some(cached[4..].iter().copied().map(tag_to_media).collect());
    }
    None
}

pub(crate) fn write_cached_archive_media(arc: &Archive, media: &[Media]) {
    let key = archive_media_cache_key(arc);
    if let Ok(count) = u32::try_from(media.len()) {
        let mut buf = Vec::with_capacity(4 + media.len());
        buf.extend_from_slice(&count.to_le_bytes());
        buf.extend(media.iter().copied().map(media_to_tag));
        let _ = cache::write_bytes_for(INDEX_CACHE_SCOPE, &key, INDEX_CACHE_MAGIC, &buf, &arc.path);
    }
}

/// 批量探测封包内每个成员的真实媒体类型，结果缓存在本地缓存池 `engine/bgi/index`。
#[must_use]
pub fn probe_archive_media(arc: &Archive) -> Vec<Media> {
    if let Some(cached) = read_cached_archive_media(arc) {
        return cached;
    }

    // 按封包内字节偏移升序分块并行读取，兼顾局部顺序性与多核吞吐。
    let mut order: Vec<usize> = (0..arc.entries.len()).collect();
    order.sort_unstable_by_key(|&mi| arc.entries[mi].offset);
    let pairs: Vec<(usize, Media)> = order
        .par_chunks(256)
        .flat_map_iter(|chunk| {
            chunk.iter().map(|&mi| {
                let e = &arc.entries[mi];
                let m = match arc.raw_slice(mi) {
                    Ok(raw) => quick_media("", &e.name, raw, e.size as usize),
                    Err(_) => Media::Binary,
                };
                (mi, m)
            })
        })
        .collect();
    let mut media = vec![Media::Binary; arc.entries.len()];
    for (mi, m) in pairs {
        media[mi] = m;
    }

    write_cached_archive_media(arc, &media);
    media
}

#[must_use]
pub fn classify_unwrapped(name: &str, data: &[u8]) -> MemberKind {
    if let Some(meta) = images::probe_unwrapped(data) {
        return MemberKind::Image(meta.kind);
    }
    if bm::is_bm(data) {
        return MemberKind::BmMovie;
    }
    let low = name.to_ascii_lowercase();
    if data.starts_with(b"OggS") && vnab_core::media::is_ogg_video(data) {
        return MemberKind::Video;
    }
    if audio::is_bw(data)
        || (data.starts_with(b"OggS") && !vnab_core::media::is_ogg_video(data))
        || (data.len() >= 12 && &data[..4] == b"RIFF" && &data[8..12] == b"WAVE")
    {
        return MemberKind::Audio;
    }
    if is_video_ext(&low) || (data.len() >= 12 && &data[4..8] == b"ftyp") {
        return MemberKind::Video;
    }
    if let Some(sk) = script::detect(data) {
        return MemberKind::Script(sk);
    }
    if let Some(dk) = data::detect(name, data) {
        return MemberKind::Data(dk);
    }
    MemberKind::Binary
}

#[must_use]
pub fn is_video_ext(low_name: &str) -> bool {
    [".mp4", ".mpg", ".mpeg", ".wmv", ".avi", ".mkv", ".ogv", ".webm"].iter().any(|e| low_name.ends_with(e))
}

/// 从 `setupforgallery` 等脚本中提取的官方 CG 鉴赏分组。
#[derive(Debug, Clone)]
pub struct CgGroup {
    pub page: i32,
    pub slot: i32,
    pub thumbnail: String,
    pub members: Vec<String>,
}

/// 游戏元信息（从 `ipl._bp`、`setup`、`setupforgallery` 与 EXE PE 提取）。
#[derive(Debug, Clone, Default)]
pub struct GameMeta {
    pub title: String,
    pub screen: Option<(u32, u32)>,
    pub player_names: Vec<String>,
    pub exe_arch: String,
    pub exe_name: String,
    pub cg_groups: Vec<CgGroup>,
}

/// 已打开的一份 BGI 游戏封包与索引上下文。
#[derive(Debug)]
pub struct BgiData {
    pub root: PathBuf,
    pub work: PathBuf,
    /// `(稳定相对键（无 .arc，`/` 分隔）, 封包实例)`
    pub archives: Vec<(String, Arc<Archive>)>,
    /// 成员名（小写，`/` 分隔） → `(封包下标, 成员下标)`，按加载次序后盖前
    pub by_member: HashMap<String, (usize, usize)>,
    /// 重名成员名（小写，`/` 分隔） → 按加载先后出现过的全部 `(封包下标, 成员下标)`（仅存长度 ≥ 2 的 update 覆盖链）
    pub occurrences: HashMap<String, Vec<(usize, usize)>>,
    pub saves: Vec<PathBuf>,
    pub meta: GameMeta,
}

impl BgiData {
    pub fn open(root: PathBuf, work: Option<PathBuf>) -> Result<Self> {
        let work = work.unwrap_or_else(|| vnab_core::workplace::default_for(&root));
        let arc_paths = discover_archives(&root)?;
        let mut stem_counts: HashMap<String, usize> = HashMap::new();
        for p in &arc_paths {
            let st = p.file_stem().map_or_else(String::new, |s| s.to_string_lossy().to_ascii_lowercase());
            *stem_counts.entry(st).or_default() += 1;
        }
        let archives: Vec<(String, Arc<Archive>)> = arc_paths
            .par_iter()
            .map(|p| {
                let rel = p.strip_prefix(&root).unwrap_or(p);
                let stem = p.file_stem().map_or_else(|| "archive".to_owned(), |s| s.to_string_lossy().into_owned());
                let key = if stem_counts.get(&stem.to_ascii_lowercase()).copied().unwrap_or(0) <= 1 {
                    stem
                } else {
                    rel.with_extension("").to_string_lossy().replace(['\\', '/'], "__")
                };
                let a = Arc::new(Archive::open(p)?);
                Ok((key, a))
            })
            .collect::<Result<_>>()?;
        let total_entries: usize = archives.iter().map(|(_, a)| a.entries.len()).sum();
        let mut by_member: HashMap<String, (usize, usize)> = HashMap::with_capacity(total_entries);
        let mut occurrences: HashMap<String, Vec<(usize, usize)>> = HashMap::new();
        for (ai, (_, a)) in archives.iter().enumerate() {
            for (mi, e) in a.entries.iter().enumerate() {
                let norm = if e.name.contains('\\') { e.name.replace('\\', "/").to_ascii_lowercase() } else { e.name.to_ascii_lowercase() };
                match by_member.entry(norm) {
                    MapEntry::Vacant(v) => {
                        v.insert((ai, mi));
                    }
                    MapEntry::Occupied(mut o) => {
                        let prev = o.insert((ai, mi));
                        let key = o.key().clone();
                        occurrences.entry(key).or_insert_with(|| vec![prev]).push((ai, mi));
                    }
                }
            }
        }
        let saves = discover_saves(&root)?;
        let meta = inspect_meta(&root, &archives, &by_member)?;
        Ok(Self { root, work, archives, by_member, occurrences, saves, meta })
    }

    /// 查找指定封包（支持相对路径 `Archive/data01000` / `Archive/data01000.arc`、稳定键、文件名、纯名或绝对路径）。
    pub fn select_archives(&self, selectors: &[String]) -> Result<Vec<usize>> {
        if selectors.is_empty() {
            return Ok((0..self.archives.len()).collect());
        }
        let mut out = Vec::new();
        for sel in selectors {
            let norm = sel.replace('\\', "/");
            let norm_trimmed = norm.trim_start_matches("./");
            let want = if norm_trimmed.len() >= 4 && norm_trimmed[norm_trimmed.len() - 4..].eq_ignore_ascii_case(".arc") {
                &norm_trimmed[..norm_trimmed.len() - 4]
            } else {
                norm_trimmed
            };
            let matches: Vec<usize> = self
                .archives
                .iter()
                .enumerate()
                .filter(|(_, (key, a))| {
                    let rel = a.path.strip_prefix(&self.root).unwrap_or(&a.path);
                    let rel_str = rel.to_string_lossy().replace('\\', "/");
                    let rel_no_ext = rel.with_extension("").to_string_lossy().replace('\\', "/");
                    key.eq_ignore_ascii_case(want)
                        || rel_str.eq_ignore_ascii_case(norm_trimmed)
                        || rel_no_ext.eq_ignore_ascii_case(want)
                        || a.path.file_name().is_some_and(|n| n.to_string_lossy().eq_ignore_ascii_case(norm_trimmed))
                        || a.path.file_stem().is_some_and(|n| n.to_string_lossy().eq_ignore_ascii_case(want))
                        || a.path == Path::new(sel)
                })
                .map(|(i, _)| i)
                .collect();
            if matches.is_empty() {
                bail!("{}", trf!("找不到封包：{sel}", "archive not found: {sel}"));
            }
            for i in matches {
                if !out.contains(&i) {
                    out.push(i);
                }
            }
        }
        Ok(out)
    }

    /// 在全部已挂载封包中按成员名读取并解开外层封装。
    #[allow(clippy::type_complexity)]
    pub fn read_member_unwrapped(&self, name: &str) -> Result<Option<(Vec<u8>, Wrapper, usize, usize)>> {
        let want = if name.contains('\\') { name.replace('\\', "/").to_ascii_lowercase() } else { name.to_ascii_lowercase() };
        let Some(&(ai, mi)) = self.by_member.get(&want) else {
            return Ok(None);
        };
        let (bytes, wrap) = self.archives[ai].1.read_unwrapped(mi)?;
        Ok(Some((bytes, wrap, ai, mi)))
    }

    /// 查找重名成员在全部封包中的出现顺序（按加载先后，后者覆盖前者）：仅存在覆盖链时返回非空切片 `[(封包下标, 成员下标)]`。
    pub fn member_occurrences(&self, member_name: &str) -> &[(usize, usize)] {
        if self.occurrences.is_empty() {
            return &[];
        }
        let want = if member_name.contains('\\') { member_name.replace('\\', "/").to_ascii_lowercase() } else { member_name.to_ascii_lowercase() };
        self.occurrences.get(&want).map_or(&[], Vec::as_slice)
    }

    /// 若 `(active_ai, member_name)` 是生效的 update（存在更早的同名封包成员），返回最早的原版 `(封包下标, 成员下标, 显示来源名)`。
    pub fn overridden_base(&self, member_name: &str, active_ai: usize) -> Option<(usize, usize, String)> {
        let occ = self.member_occurrences(member_name);
        if occ.len() < 2 || occ.last().is_none_or(|&(a, _)| a != active_ai) {
            return None;
        }
        let &(oa, oi) = occ.first()?;
        let base_name = self.archives.get(oa)?.0.clone();
        Some((oa, oi, base_name))
    }

    /// 成员参与的覆盖链（按“原版 → 中间补丁 → 当前生效”先后排列）：返回 `(链中封包名列表, 当前封包在链中的下标)`。
    pub fn override_chain(&self, member_name: &str, current_ai: usize) -> Option<(Vec<String>, usize)> {
        let occ = self.member_occurrences(member_name);
        if occ.len() < 2 {
            return None;
        }
        let cur = occ.iter().position(|&(a, _)| a == current_ai)?;
        let names = occ.iter().filter_map(|&(a, _)| self.archives.get(a).map(|x| x.0.clone())).collect();
        Some((names, cur))
    }

    /// 某个封包回封后的输出路径：`workplace\archive\out\<相对路径>`。
    pub fn archive_out_path(&self, ai: usize) -> Result<PathBuf> {
        let p = &self.archives[ai].1.path;
        let rel = p.strip_prefix(&self.root).unwrap_or(p).to_string_lossy().replace('\\', "/");
        vnab_core::workplace::join_member(&vnab_core::workplace::ARCHIVE_OUT.under(&self.work), &rel)
    }

    /// 统计某个封包内被后续封包或同封包后置条目覆盖（存在 update）的成员数。
    #[must_use]
    pub fn updated_count_for_archive(&self, archive_idx: usize) -> usize {
        let mut n = 0usize;
        for occ in self.occurrences.values() {
            if occ.len() >= 2 {
                n += occ[..occ.len() - 1].iter().filter(|&&(ai, _)| ai == archive_idx).count();
            }
        }
        n
    }

    /// 统计全部封包中存在 update 覆盖（被后置同名条目替换）的成员条目总数。
    #[must_use]
    pub fn total_updated_members(&self) -> usize {
        (0..self.archives.len()).map(|ai| self.updated_count_for_archive(ai)).sum()
    }
}

/// 列出游戏根目录与 `Archive/`（及可选 `data/`）下的所有合法 BGI `.arc` 封包。
pub fn discover_archives(root: &Path) -> Result<Vec<PathBuf>> {
    let mut dirs = vec![root.to_path_buf()];
    for sub in ["Archive", "archive", "data", "Data"] {
        let p = root.join(sub);
        if p.is_dir() && !dirs.iter().any(|d| d.to_string_lossy().eq_ignore_ascii_case(&p.to_string_lossy())) {
            dirs.push(p);
        }
    }
    let mut out = Vec::new();
    for d in dirs {
        let rd = match std::fs::read_dir(&d) {
            Ok(rd) => rd,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => return Err(anyhow::Error::from(e).context(d.display().to_string())),
        };
        for entry in rd {
            let p = entry.with_context(|| d.display().to_string())?.path();
            if p.is_file() && p.extension().is_some_and(|x| x.eq_ignore_ascii_case("arc")) && arc::probe_file(&p)?.is_some() {
                out.push(p);
            }
        }
    }
    out.sort();
    Ok(out)
}

/// 列出游戏根目录及一级子目录（跳过 `workplace` 与隐藏目录）下的 `.gdb` 存档文件。
pub fn discover_saves(root: &Path) -> Result<Vec<PathBuf>> {
    let mut dirs = vec![root.to_path_buf()];
    if let Ok(rd) = std::fs::read_dir(root) {
        let mut subs: Vec<PathBuf> = rd
            .flatten()
            .map(|e| e.path())
            .filter(|p| {
                p.is_dir()
                    && p.file_name().is_some_and(|n| {
                        let s = n.to_string_lossy();
                        !s.starts_with('.') && !s.eq_ignore_ascii_case("workplace")
                    })
            })
            .collect();
        subs.sort();
        dirs.extend(subs);
    }
    let mut seen: HashSet<String> = HashSet::new();
    let mut out = Vec::new();
    for d in dirs {
        let rd = match std::fs::read_dir(&d) {
            Ok(rd) => rd,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => return Err(anyhow::Error::from(e).context(d.display().to_string())),
        };
        for entry in rd {
            let p = entry.with_context(|| d.display().to_string())?.path();
            if p.is_file() && p.extension().is_some_and(|x| x.eq_ignore_ascii_case("gdb")) && seen.insert(p.to_string_lossy().to_ascii_lowercase()) {
                out.push(p);
            }
        }
    }
    out.sort();
    Ok(out)
}

fn inspect_meta(root: &Path, archives: &[(String, Arc<Archive>)], by_member: &HashMap<String, (usize, usize)>) -> Result<GameMeta> {
    let mut meta = GameMeta::default();
    // 1. 扫描根目录中的 BGI 可执行文件
    if let Ok(rd) = std::fs::read_dir(root) {
        let mut exes: Vec<PathBuf> =
            rd.flatten().map(|e| e.path()).filter(|p| p.is_file() && p.extension().is_some_and(|x| x.eq_ignore_ascii_case("exe"))).collect();
        exes.sort();
        for exe in exes {
            if let Ok(Some(pe)) = PeImage::open(&exe)
                && crate::engine::BgiEngine::matches_pe(&pe)
            {
                meta.exe_name = exe.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                let raw = vnab_core::fsx::read(&exe)?;
                let pe_info = vnab_core::unpack::pe_util::PeInfo::parse(&raw).with_context(|| exe.display().to_string())?;
                meta.exe_arch = pe_info.arch_label();
                break;
            }
        }
    }
    // 2. 从 `ipl._bp` 提取屏幕分辨率
    if let Some(&(ai, mi)) = by_member.get("ipl._bp") {
        let (bytes, _) = archives[ai].1.read_unwrapped(mi).with_context(|| format!("{}/ipl._bp", archives[ai].0))?;
        let parsed = bp::parse(&bytes, Codepage::Cp932).with_context(|| format!("{}/ipl._bp", archives[ai].0))?;
        meta.screen = bp::screen_size_from_ipl(&parsed);
    }
    // 3. 从 `setup` 脚本提取游戏标题（f_SetDefaultCaption 0x13F）与默认主角姓名（f_SetDefaultName 0x109）
    if let Some(&(ai, mi)) = by_member.get("setup") {
        let (bytes, _) = archives[ai].1.read_unwrapped(mi).with_context(|| format!("{}/setup", archives[ai].0))?;
        if script::v1::is_v1(&bytes) {
            let parsed = v1::parse(&bytes, Codepage::Cp932).with_context(|| format!("{}/setup", archives[ai].0))?;
            let mut recent_strs: Vec<String> = Vec::new();
            for inst in &parsed.insts {
                match inst.op {
                    0x003 => {
                        if let Some(v1::V1Val::String { text, .. }) = inst.args.first() {
                            recent_strs.push(text.clone());
                        }
                    }
                    0x13F => {
                        if let Some(t) = recent_strs.last()
                            && !t.trim().is_empty()
                        {
                            meta.title = t.trim().to_owned();
                        }
                        recent_strs.clear();
                    }
                    0x109 => {
                        for s in recent_strs.drain(..) {
                            if !s.is_empty() {
                                meta.player_names.push(s);
                            }
                        }
                    }
                    0x03F | 0x000 | 0x07F => {}
                    _ => recent_strs.clear(),
                }
            }
        }
    }
    // 同一游戏可能同时提供普通版与扩展版目录；后者覆盖同缩略图的旧条目。
    let mut cg_by_thumb: BTreeMap<String, CgGroup> = BTreeMap::new();
    for script_name in ["setupforgallery", "setupforgallery_r18"] {
        let Some(&(ai, mi)) = by_member.get(script_name) else { continue };
        let (bytes, _) = archives[ai].1.read_unwrapped(mi).with_context(|| format!("{}/{script_name}", archives[ai].0))?;
        let parsed = v1::parse(&bytes, Codepage::Cp932).with_context(|| format!("{}/{script_name}", archives[ai].0))?;
        for group in extract_cg_groups(&parsed) {
            let key = if group.thumbnail.is_empty() { format!("{}:{}", group.page, group.slot) } else { group.thumbnail.to_ascii_lowercase() };
            cg_by_thumb.insert(key, group);
        }
    }
    meta.cg_groups = cg_by_thumb.into_values().collect();
    meta.cg_groups.sort_by_key(|group| (group.page, group.slot));
    Ok(meta)
}

/// 从官方鉴赏脚本中解析 `f_402` / `f_40a` 及其局部数组写入的 CG 差分列表。
fn extract_cg_groups(script: &v1::V1Script) -> Vec<CgGroup> {
    let mut groups = Vec::new();
    let mut array_members: BTreeMap<i32, String> = BTreeMap::new();
    let mut last_ints: Vec<i32> = Vec::new();
    let mut last_str: Option<String> = None;
    let mut idx_for_move: Option<i32> = None;
    let mut saw_mul4 = false;
    let mut local_values: HashMap<i32, i32> = HashMap::new();

    for (pos, inst) in script.insts.iter().enumerate() {
        match inst.op {
            0x000 => {
                if let Some(v1::V1Val::I32(v)) = inst.args.first() {
                    if *v == 4 && !last_ints.is_empty() {
                        idx_for_move = last_ints.last().copied();
                    }
                    last_ints.push(*v);
                }
            }
            0x022 => {
                saw_mul4 = idx_for_move.is_some();
            }
            0x003 => {
                if let Some(v1::V1Val::String { text, .. }) = inst.args.first() {
                    last_str = Some(text.clone());
                }
            }
            0x009 => {
                if pos >= 2
                    && script.insts[pos - 2].op == 0x002
                    && script.insts[pos - 1].op == 0x000
                    && let (Some(v1::V1Val::I32(off)), Some(v1::V1Val::I32(value))) = (script.insts[pos - 2].args.first(), script.insts[pos - 1].args.first())
                {
                    local_values.insert(*off, *value);
                }
                if saw_mul4 && let (Some(idx), Some(name)) = (idx_for_move, last_str.take()) {
                    array_members.insert(idx, name);
                }
                saw_mul4 = false;
                idx_for_move = None;
            }
            0x402 | 0x40A => {
                let thumb = last_str.take().unwrap_or_default();
                let n = last_ints.len();
                // f_40a: 缩略图后面的整数是页内槽号，末尾局部变量保存图库页号。
                let (page, slot) = if inst.op == 0x40A {
                    let page = if pos >= 2 && script.insts[pos - 1].op == 0x008 && script.insts[pos - 2].op == 0x002 {
                        match script.insts[pos - 2].args.first() {
                            Some(v1::V1Val::I32(off)) => local_values.get(off).copied().unwrap_or(0),
                            _ => 0,
                        }
                    } else {
                        0
                    };
                    let slot = last_ints.last().copied().unwrap_or(groups.len() as i32);
                    (page, slot)
                } else {
                    (last_ints.last().copied().unwrap_or(0), if n >= 2 { last_ints[n - 2] } else { groups.len() as i32 })
                };
                let members: Vec<String> = array_members.values().filter(|s| !s.is_empty()).cloned().collect();
                // f_40a 也登记背景鉴赏；背景留在“其他”页，不混入事件 CG。
                if !members.is_empty() && !thumb.to_ascii_lowercase().contains("tmb_bg") {
                    groups.push(CgGroup { page, slot, thumbnail: thumb, members });
                }
                array_members.clear();
                last_ints.clear();
            }
            _ => {}
        }
    }
    groups
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::codec::{encode_dsc, encode_sdc, wrap_bse};

    #[test]
    fn extracts_early_bgi_f40a_cg_differences() {
        let asm = "#v1\n#encoding cp932\n\tpush_base_offset(140);\n\tpush_dword(2);\n\tmove(2);\n\
            \tpush_base_offset(396);\n\tpush_dword(0);\n\tpush_dword(4);\n\tmul();\n\tadd();\n\tpush_string(\"ev301a\");\n\tmove(2);\n\
            \tpush_base_offset(396);\n\tpush_dword(1);\n\tpush_dword(4);\n\tmul();\n\tadd();\n\tpush_string(\"ev301b\");\n\tmove(2);\n\
            \tpush_base_offset(268);\n\tpush_base_offset(396);\n\tpush_dword(2);\n\tpush_string(\"tmb_ev301\");\n\tpush_dword(0);\n\tpush_base_offset(140);\n\tload(2);\n\tusr_::f_40a();\n\tret();\n";
        let script = v1::parse(&v1::assemble(asm, None).unwrap(), Codepage::Cp932).unwrap();
        let groups = extract_cg_groups(&script);
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].thumbnail, "tmb_ev301");
        assert_eq!(groups[0].members, ["ev301a", "ev301b"]);
        assert_eq!((groups[0].page, groups[0].slot), (2, 0));
    }

    #[test]
    fn quick_media_peels_wrappers_without_archive_guessing() {
        let mut bse_hdr = [0u8; 16];
        bse_hdr[..8].copy_from_slice(b"BSE 1.0\0");
        bse_hdr[8..10].copy_from_slice(&0x101u16.to_le_bytes());
        bse_hdr[12..16].copy_from_slice(&0xDEAD_BEEFu32.to_le_bytes());

        // 置于 "weird_pack" 封包内的 BSE 封装 CBG 图片
        let frame = vnab_core::browse::Frame { width: 4, height: 4, channels: 4, pixels: vec![200; 64], delay_ms: 0 };
        let cbg = images::encode_cbg_v1(&frame, 32, None).unwrap();
        let bse_cbg = wrap_bse(&cbg, &bse_hdr).unwrap();
        assert_eq!(quick_media("weird_pack", "pic01", &bse_cbg, bse_cbg.len()), Media::Image);

        // 置于 "data02_img" 中的 DSC 封装 v1 脚本，仍必须识别为脚本而非图片
        let scr = v1::assemble("#v1\n#encoding cp932\n\tf_01b();\n", None).unwrap();
        let dsc_scr = encode_dsc(&scr, None).unwrap();
        assert_eq!(quick_media("data02_img", "main", &dsc_scr, dsc_scr.len()), Media::Script);

        // SDC 封装的 GDB 存档，必须识别为数据
        let mut gdb_raw = Vec::new();
        gdb_raw.extend_from_slice(data::GDB_MAGIC);
        gdb_raw.resize(64, 0);
        let sdc_gdb = encode_sdc(&gdb_raw, 0x308, &[]).unwrap();
        assert_eq!(quick_media("misc", "BGI.gdb", &sdc_gdb, sdc_gdb.len()), Media::Data);

        // DSC 封装的 StringsDB，必须识别为数据
        let mut sdb = vec![0u8; 4 + 32];
        sdb[..4].copy_from_slice(&1u32.to_le_bytes());
        let dsc_sdb = encode_dsc(&sdb, None).unwrap();
        assert_eq!(quick_media("data01000", "StringsDB", &dsc_sdb, dsc_sdb.len()), Media::Data);

        // DSC 封装的 ScenarioDB，必须识别为数据
        let mut scdb = vec![0u8; 4 + 64];
        scdb[..4].copy_from_slice(&1u32.to_le_bytes());
        let dsc_scdb = encode_dsc(&scdb, None).unwrap();
        assert_eq!(quick_media("data01000", "ScenarioDB", &dsc_scdb, dsc_scdb.len()), Media::Data);

        // DSC 封装的原始 BGI 图片，解包长度满足 16 + w*h*bpp/8，必须识别为图片
        let mut raw_img = vec![0u8; 16 + 4 * 4 * 4];
        raw_img[0..2].copy_from_slice(&4u16.to_le_bytes());
        raw_img[2..4].copy_from_slice(&4u16.to_le_bytes());
        raw_img[4..6].copy_from_slice(&32u16.to_le_bytes());
        let dsc_raw = encode_dsc(&raw_img, None).unwrap();
        assert_eq!(quick_media("data01000", "raw01", &dsc_raw, dsc_raw.len()), Media::Image);

        // DSC 封装的 BWEF 口型包络文件，必须识别为数据
        let bwef = data::encode_bwef(
            &data::BwefDoc {
                format: "bwef".into(),
                encoding: Some("cp932".into()),
                version: 1,
                reserved: 0,
                header_size: data::BWEF_DEFAULT_HEADER_SIZE,
                frame_ms: 40,
                voice: "tu_0002".into(),
                frames: vec![0, 1, 2, 1, 0],
                header_tail_hex: String::new(),
            },
            None,
        )
        .unwrap();
        let dsc_bwef = encode_dsc(&bwef, None).unwrap();
        assert_eq!(quick_media("data04100", "tu_0002+", &dsc_bwef, dsc_bwef.len()), Media::Data);
        assert_eq!(classify_member("tu_0002+", &dsc_bwef), (MemberKind::Data(DataKind::Bwef), true));

        // Ogg Theora (.ogv) 必须识别为 Video 而非 Audio（即使无扩展名）。
        let mut ogv = vec![0u8; 48];
        ogv[..4].copy_from_slice(b"OggS");
        ogv[26] = 1;
        ogv[27] = 7;
        ogv[28..35].copy_from_slice(b"\x80theora");
        assert_eq!(quick_media("movie", "op01", &ogv, ogv.len()), Media::Video);
        assert_eq!(classify_unwrapped("op01", &ogv), MemberKind::Video);
    }

    #[test]
    fn select_archives_accepts_relative_path_and_discover_saves_scans_subdirs() {
        let tmp = std::env::temp_dir().join(format!("vnab-bgi-game-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(tmp.join("Archive")).unwrap();
        std::fs::create_dir_all(tmp.join("SaveDir")).unwrap();
        std::fs::create_dir_all(tmp.join("workplace")).unwrap();
        let arc_path = tmp.join("Archive").join("data01000.arc");
        arc::pack_new(&arc_path, arc::Version::Arc2, &[("test", b"hello")]).unwrap();
        std::fs::write(tmp.join("SaveDir").join("BGI.gdb"), b"dummy").unwrap();
        std::fs::write(tmp.join("workplace").join("ignored.gdb"), b"dummy").unwrap();

        let data = BgiData::open(tmp.clone(), None).unwrap();
        assert_eq!(data.select_archives(&["Archive/data01000".to_owned()]).unwrap(), vec![0]);
        assert_eq!(data.select_archives(&["archive\\data01000.arc".to_owned()]).unwrap(), vec![0]);
        assert_eq!(data.select_archives(&["data01000".to_owned()]).unwrap(), vec![0]);
        assert_eq!(data.saves.len(), 1);
        assert!(data.saves[0].ends_with("BGI.gdb"));

        let media1 = probe_archive_media(&data.archives[0].1);
        let media2 = probe_archive_media(&data.archives[0].1);
        assert_eq!(media1, media2);
        let _ = std::fs::remove_dir_all(&tmp);
    }
}
