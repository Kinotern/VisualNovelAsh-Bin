//! CLI（`vnab search`）与 GUI（Ctrl+F）共享的引擎无关全局资源搜索。
//!
//! 支持双重正则过滤：
//! - 内容查询正则（`Query::regex`）：对文件名、可读文本行（`Game::search_text`）与原始字节执行正则匹配。
//! - 目标路径过滤（`Query::target` + `Query::target_regex`）：检查文件内容前先按路径/文件名筛选（默认正则，可切换子串）；查询串为空而目标过滤非空时直接列出匹配文件名。

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use anyhow::{Context as _, Result, bail};
use rayon::prelude::*;
use regex::{Regex, RegexBuilder, bytes as regex_bytes};

use crate::Task;
use crate::browse::{EngineSettings, Item, ItemKind, Loc, Media, Tag, setting_str};
use crate::encoding::Codepage;
use crate::engine::Game;

/// 单文件最多保留的命中条数，超出部分计入 `FileHits::more`。
pub const MAX_PER_FILE: usize = 50;
/// 超过此阈值的文件（如视频）跳过原始字节扫描，仅匹配文件名与可读文本。
pub const MAX_BYTES: u64 = 256 << 20;
/// 正则 DFA 大小上限（10 MiB），防止病态正则耗尽内存。
const REGEX_SIZE_LIMIT: usize = 10 << 20;
/// [`run_with_lister`] 中单次 rayon 并行批次处理的连续普通文件数。
const PAR_FILE_BATCH: usize = 64;

/// GUI 与 CLI 共用的搜索参数。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Query {
    pub text: String,
    /// 将 `text` 视作正则表达式（作用于文件名与内容）。
    pub regex: bool,
    /// 目标路径 / 文件名过滤条件（非空时仅检查匹配的文件）。
    pub target: String,
    /// 将 `target` 视作正则表达式（默认 `true`；`false` 为字面子串匹配）。
    pub target_regex: bool,
    pub names: bool,
    pub content: bool,
    pub hex: bool,
    pub case: bool,
    /// 最多返回命中的文件数；`None` 表示不限。
    pub limit: Option<usize>,
}

impl Default for Query {
    fn default() -> Self {
        Self { text: String::new(), regex: false, target: String::new(), target_regex: true, names: true, content: true, hex: false, case: false, limit: None }
    }
}

/// 单条命中的文件内位置类型。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Where {
    /// 命中文件名或路径。
    Name,
    /// 命中可读文本行：0-based 行号与截断后的行内容。
    Line { line: usize, text: String },
    /// 命中原始字节：字节偏移与匹配形式（`hex`、`UTF-8`、`UTF-16LE`、编码名或 `regex`）。
    Offset { offset: u64, form: String },
}

/// 单个文件内的全部命中汇总。
#[derive(Debug, Clone)]
pub struct FileHits {
    /// 从搜索起点到该文件的层级路径链。
    pub chain: Vec<String>,
    /// 展示路径（`item.loc.name()`）。
    pub shown: String,
    pub key: String,
    pub hits: Vec<Where>,
    /// 超出 [`MAX_PER_FILE`] 上限的溢出命中数。
    pub more: usize,
}

/// 实时搜索进度计数器。
#[derive(Default)]
pub struct Progress {
    pub files: AtomicU64,
    pub found: AtomicU64,
    pub current: std::sync::Mutex<String>,
}

/// 搜索起始位置。
pub struct Start {
    pub item: Item,
    pub chain: Vec<String>,
}

/// 解析十六进制字节模式（支持 `4A 4B`、`4a4b`、`0x4A,0x4B`）。
#[must_use]
pub fn parse_hex(s: &str) -> Option<Vec<u8>> {
    let digits: String = s.replace("0x", " ").replace("0X", " ").chars().filter(|c| !c.is_whitespace() && *c != ',').collect();
    if digits.is_empty() || !digits.len().is_multiple_of(2) {
        return None;
    }
    (0..digits.len()).step_by(2).map(|i| u8::from_str_radix(digits.get(i..i + 2)?, 16).ok()).collect()
}

/// 选取含至少一个非零字节的最长连续非 ASCII 字母切片，
/// 以便先用 SIMD `memmem` 过滤候选位置，再做不区分大小写复核。
fn longest_non_alpha_anchor(pat: &[u8]) -> Option<(usize, usize)> {
    let mut best: Option<(usize, usize)> = None;
    let mut i = 0usize;
    while i < pat.len() {
        if pat[i].is_ascii_alphabetic() {
            i += 1;
            continue;
        }
        let start = i;
        let mut has_nonzero = false;
        while i < pat.len() && !pat[i].is_ascii_alphabetic() {
            has_nonzero |= pat[i] != 0;
            i += 1;
        }
        let len = i - start;
        if has_nonzero && best.is_none_or(|(_, bl)| len > bl) {
            best = Some((start, len));
        }
    }
    best
}

/// 选取含非零字节的最长连续精确（非 ASCII 字母）UTF-16LE 码元段，
/// 返回其在 `pat` 内的字节 `(offset, length)`。
fn longest_utf16le_exact_anchor(pat: &[u8]) -> Option<(usize, usize)> {
    let units = pat.as_chunks::<2>().0;
    let mut best: Option<(usize, usize)> = None;
    let mut u = 0usize;
    while u < units.len() {
        if units[u][1] == 0 && units[u][0].is_ascii_alphabetic() {
            u += 1;
            continue;
        }
        let start = u;
        let mut has_nonzero = false;
        while u < units.len() && !(units[u][1] == 0 && units[u][0].is_ascii_alphabetic()) {
            has_nonzero |= units[u][0] != 0 || units[u][1] != 0;
            u += 1;
        }
        let byte_len = (u - start) * 2;
        if has_nonzero && best.is_none_or(|(_, bl)| byte_len > bl) {
            best = Some((start * 2, byte_len));
        }
    }
    best
}

#[inline]
fn eq_utf16le_ci(slice: &[u8], pat: &[u8]) -> bool {
    slice.as_chunks::<2>().0.iter().zip(pat.as_chunks::<2>().0).all(|(&[a0, a1], &[b0, b1])| {
        if a1 != b1 {
            return false;
        }
        if b1 == 0 && b0.is_ascii_alphabetic() { a0.eq_ignore_ascii_case(&b0) } else { a0 == b0 }
    })
}

/// SIMD 加速的首个字节子串查找（`fold = true` 时忽略 ASCII 大小写）。
#[must_use]
pub fn find_bytes_first(hay: &[u8], pat: &[u8], fold: bool) -> Option<usize> {
    if pat.is_empty() || pat.len() > hay.len() {
        return None;
    }
    if !fold || !pat.iter().any(u8::is_ascii_alphabetic) {
        return memchr::memmem::find(hay, pat);
    }
    let mlen = pat.len();
    if let Some((off, alen)) = longest_non_alpha_anchor(pat) {
        let tail = mlen - (off + alen);
        let end = hay.len() - tail;
        let finder = memchr::memmem::Finder::new(&pat[off..off + alen]);
        let mut pos = off;
        while pos + alen <= end {
            let rel = finder.find(&hay[pos..end])?;
            let anchor_at = pos + rel;
            let at = anchor_at - off;
            if hay[at..at + mlen].eq_ignore_ascii_case(pat) {
                return Some(at);
            }
            pos = anchor_at + 1;
        }
        return None;
    }
    let lo = pat[0].to_ascii_lowercase();
    let hi = pat[0].to_ascii_uppercase();
    let end = hay.len() - mlen + 1;
    let mut pos = 0usize;
    while pos < end {
        let rel = memchr::memchr2(lo, hi, &hay[pos..end])?;
        let at = pos + rel;
        if hay[at..at + mlen].eq_ignore_ascii_case(pat) {
            return Some(at);
        }
        pos = at + 1;
    }
    None
}

/// SIMD 加速的首个 UTF-16LE 字节查找（`fold` 仅折叠 `hi == 0` 的 ASCII 码元）。
#[must_use]
pub fn find_utf16le_first(hay: &[u8], pat: &[u8], fold: bool) -> Option<usize> {
    if !fold || pat.is_empty() || !pat.len().is_multiple_of(2) || pat.len() > hay.len() {
        return find_bytes_first(hay, pat, false);
    }
    if !pat.as_chunks::<2>().0.iter().any(|&[b0, b1]| b1 == 0 && b0.is_ascii_alphabetic()) {
        return memchr::memmem::find(hay, pat);
    }
    let mlen = pat.len();
    if let Some((off, alen)) = longest_utf16le_exact_anchor(pat) {
        let tail = mlen - (off + alen);
        let end = hay.len() - tail;
        let finder = memchr::memmem::Finder::new(&pat[off..off + alen]);
        let mut pos = off;
        while pos + alen <= end {
            let rel = finder.find(&hay[pos..end])?;
            let anchor_at = pos + rel;
            let at = anchor_at - off;
            if eq_utf16le_ci(&hay[at..at + mlen], pat) {
                return Some(at);
            }
            pos = anchor_at + 1;
        }
        return None;
    }
    let lo = pat[0].to_ascii_lowercase();
    let hi = pat[0].to_ascii_uppercase();
    let end = hay.len() - mlen + 1;
    let mut pos = 0usize;
    while pos < end {
        let rel = memchr::memchr2(lo, hi, &hay[pos..end])?;
        let at = pos + rel;
        if hay[at + 1] == 0 && eq_utf16le_ci(&hay[at..at + mlen], pat) {
            return Some(at);
        }
        pos = at + 1;
    }
    None
}

/// SIMD 加速的字节子串搜索（`fold` 忽略 ASCII 大小写），最多返回 `max` 个不重叠命中。
#[must_use]
pub fn find_bytes(hay: &[u8], pat: &[u8], fold: bool, max: usize) -> (Vec<usize>, usize) {
    let mut out = Vec::new();
    let mut more = 0usize;
    if pat.is_empty() || pat.len() > hay.len() {
        return (out, 0);
    }
    let mlen = pat.len();
    if !fold || !pat.iter().any(u8::is_ascii_alphabetic) {
        let finder = memchr::memmem::Finder::new(pat);
        let mut pos = 0usize;
        while pos + mlen <= hay.len() {
            let Some(rel) = finder.find(&hay[pos..]) else { break };
            let at = pos + rel;
            if out.len() < max {
                out.push(at);
            } else {
                more += 1;
            }
            pos = at.saturating_add(mlen);
        }
        return (out, more);
    }
    if let Some((off, alen)) = longest_non_alpha_anchor(pat) {
        let tail = mlen - (off + alen);
        let end = hay.len() - tail;
        let finder = memchr::memmem::Finder::new(&pat[off..off + alen]);
        let mut pos = off;
        while pos + alen <= end {
            let Some(rel) = finder.find(&hay[pos..end]) else { break };
            let anchor_at = pos + rel;
            let at = anchor_at - off;
            if hay[at..at + mlen].eq_ignore_ascii_case(pat) {
                if out.len() < max {
                    out.push(at);
                } else {
                    more += 1;
                }
                pos = at.saturating_add(mlen).saturating_add(off);
            } else {
                pos = anchor_at + 1;
            }
        }
        return (out, more);
    }
    let lo = pat[0].to_ascii_lowercase();
    let hi = pat[0].to_ascii_uppercase();
    let end = hay.len() - mlen + 1;
    let mut pos = 0usize;
    while pos < end {
        let Some(rel) = memchr::memchr2(lo, hi, &hay[pos..end]) else { break };
        let at = pos + rel;
        if hay[at..at + mlen].eq_ignore_ascii_case(pat) {
            if out.len() < max {
                out.push(at);
            } else {
                more += 1;
            }
            pos = at.saturating_add(mlen);
        } else {
            pos = at + 1;
        }
    }
    (out, more)
}

/// SIMD 加速的 UTF-16LE 字节搜索：`fold` 为真时仅折叠 `hi == 0` 的 ASCII 码元，避免破坏 CJK 码元。
#[must_use]
pub fn find_utf16le(hay: &[u8], pat: &[u8], fold: bool, max: usize) -> (Vec<usize>, usize) {
    if !fold || pat.is_empty() || !pat.len().is_multiple_of(2) || pat.len() > hay.len() {
        return find_bytes(hay, pat, false, max);
    }
    if !pat.as_chunks::<2>().0.iter().any(|&[b0, b1]| b1 == 0 && b0.is_ascii_alphabetic()) {
        return find_bytes(hay, pat, false, max);
    }
    let mut out = Vec::new();
    let mut more = 0usize;
    let mlen = pat.len();
    if let Some((off, alen)) = longest_utf16le_exact_anchor(pat) {
        let tail = mlen - (off + alen);
        let end = hay.len() - tail;
        let finder = memchr::memmem::Finder::new(&pat[off..off + alen]);
        let mut pos = off;
        while pos + alen <= end {
            let Some(rel) = finder.find(&hay[pos..end]) else { break };
            let anchor_at = pos + rel;
            let at = anchor_at - off;
            if eq_utf16le_ci(&hay[at..at + mlen], pat) {
                if out.len() < max {
                    out.push(at);
                } else {
                    more += 1;
                }
                pos = at.saturating_add(mlen).saturating_add(off);
            } else {
                pos = anchor_at + 1;
            }
        }
        return (out, more);
    }
    let lo = pat[0].to_ascii_lowercase();
    let hi = pat[0].to_ascii_uppercase();
    let end = hay.len() - mlen + 1;
    let mut pos = 0usize;
    while pos < end {
        let Some(rel) = memchr::memchr2(lo, hi, &hay[pos..end]) else { break };
        let at = pos + rel;
        if hay[at + 1] == 0 && eq_utf16le_ci(&hay[at..at + mlen], pat) {
            if out.len() < max {
                out.push(at);
            } else {
                more += 1;
            }
            pos = at.saturating_add(mlen);
        } else {
            pos = at + 1;
        }
    }
    (out, more)
}

/// 将查询字符串编码为去重后的字节模式列表（UTF-8、UTF-16LE 及读取编码）。
#[must_use]
pub fn text_patterns(text: &str, read: Option<Codepage>) -> Vec<(String, Vec<u8>)> {
    let mut out: Vec<(String, Vec<u8>)> = vec![("UTF-8".into(), text.as_bytes().to_vec())];
    out.push(("UTF-16LE".into(), text.encode_utf16().flat_map(u16::to_le_bytes).collect()));
    let cps = match read {
        Some(cp) => vec![cp],
        None => vec![Codepage::Cp932, Codepage::Gbk],
    };
    for cp in cps {
        if let Some(b) = crate::encoding::encode_plain(text, cp)
            && !out.iter().any(|(_, x)| *x == b)
        {
            out.push((cp.name().to_owned(), b));
        }
    }
    out
}

#[derive(Debug, Clone)]
enum MatchKind {
    Exact,
    Utf8Fold,
    Utf16LeFold,
}

#[derive(Debug, Clone)]
enum TargetFilter {
    Any,
    Regex(Regex),
    Literal { text: String, lower: String, case: bool },
}

impl TargetFilter {
    fn matches(&self, loc_name: &str, leaf_name: &str) -> bool {
        match self {
            TargetFilter::Any => true,
            TargetFilter::Regex(re) => {
                if re.is_match(loc_name) || re.is_match(leaf_name) {
                    return true;
                }
                if loc_name.contains('\\') {
                    let slash = loc_name.replace('\\', "/");
                    return re.is_match(&slash);
                }
                false
            }
            TargetFilter::Literal { text, lower, case } => {
                if *case {
                    loc_name.contains(text) || leaf_name.contains(text) || (loc_name.contains('\\') && loc_name.replace('\\', "/").contains(text))
                } else {
                    let low_loc = loc_name.to_lowercase();
                    low_loc.contains(lower)
                        || leaf_name.to_lowercase().contains(lower)
                        || (low_loc.contains('\\') && low_loc.replace('\\', "/").contains(lower))
                }
            }
        }
    }
}

/// 编译并校验查询正则表达式。
pub fn compile_query_regex(pattern: &str, case: bool) -> Result<Regex> {
    RegexBuilder::new(pattern)
        .case_insensitive(!case)
        .size_limit(REGEX_SIZE_LIMIT)
        .build()
        .map_err(|e| anyhow::anyhow!("{}", trf!("搜索字符串正则无效：{e}", "Invalid search regex: {e}")))
}

/// 编译并校验目标路径过滤正则表达式。
pub fn compile_target_regex(pattern: &str, case: bool) -> Result<Regex> {
    RegexBuilder::new(pattern)
        .case_insensitive(!case)
        .size_limit(REGEX_SIZE_LIMIT)
        .build()
        .map_err(|e| anyhow::anyhow!("{}", trf!("搜索对象正则无效：{e}", "Invalid target regex: {e}")))
}

/// 已预编译的搜索查询，用于逐文件快速匹配。
#[derive(Debug, Clone)]
pub struct PreparedQuery {
    text: String,
    text_lower: String,
    text_regex: Option<Regex>,
    bytes_regex: Option<regex_bytes::Regex>,
    target: TargetFilter,
    target_only: bool,
    names: bool,
    content: bool,
    hex: bool,
    case: bool,
    hex_pattern: Option<(String, Vec<u8>)>,
    patterns: Vec<(String, Vec<u8>, MatchKind)>,
}

impl PreparedQuery {
    pub fn try_new(q: &Query, read: Option<Codepage>) -> Result<Self> {
        let target_raw = q.target.trim();
        let target = if target_raw.is_empty() {
            TargetFilter::Any
        } else if q.target_regex {
            TargetFilter::Regex(compile_target_regex(target_raw, q.case)?)
        } else {
            TargetFilter::Literal { text: target_raw.to_owned(), lower: target_raw.to_lowercase(), case: q.case }
        };

        let text_empty = q.text.trim().is_empty();
        if text_empty && matches!(target, TargetFilter::Any) {
            bail!("{}", tr!("输入搜索内容或搜索对象筛选条件", "Enter a search query or target filter"));
        }
        let target_only = text_empty && !matches!(target, TargetFilter::Any);

        let mut text_regex = None;
        let mut bytes_regex = None;
        let mut hex_pattern = None;
        let mut patterns = Vec::new();

        if !text_empty {
            if q.hex
                && let Some(b) = parse_hex(&q.text)
            {
                hex_pattern = Some((tr!("十六进制", "hex").to_owned(), b));
            }
            if q.regex {
                let re = compile_query_regex(&q.text, q.case)?;
                if q.content {
                    let bre = regex_bytes::RegexBuilder::new(&q.text)
                        .case_insensitive(!q.case)
                        .size_limit(REGEX_SIZE_LIMIT)
                        .build()
                        .or_else(|_| regex_bytes::RegexBuilder::new(&q.text).case_insensitive(!q.case).unicode(false).size_limit(REGEX_SIZE_LIMIT).build())
                        .with_context(|| trf!("字节正则表达式编译失败：{}", "Failed to compile byte regex: {}", q.text))?;
                    bytes_regex = Some(bre);
                }
                text_regex = Some(re);
            } else if q.content {
                for (form, bytes) in text_patterns(&q.text, read) {
                    let kind = if q.case {
                        MatchKind::Exact
                    } else if form == "UTF-8" {
                        MatchKind::Utf8Fold
                    } else if form == "UTF-16LE" {
                        MatchKind::Utf16LeFold
                    } else {
                        MatchKind::Exact
                    };
                    patterns.push((form, bytes, kind));
                }
            }
        }
        Ok(Self {
            text: q.text.clone(),
            text_lower: q.text.to_lowercase(),
            text_regex,
            bytes_regex,
            target,
            target_only,
            names: q.names,
            content: q.content,
            hex: q.hex,
            case: q.case,
            hex_pattern,
            patterns,
        })
    }

    #[must_use]
    pub fn matches_target(&self, item: &Item) -> bool {
        self.target.matches(&item.loc.name(), &item.name)
    }

    fn contains(&self, hay: &str) -> bool {
        if let Some(re) = &self.text_regex {
            re.is_match(hay)
        } else if self.case {
            hay.contains(&self.text)
        } else {
            hay.to_lowercase().contains(&self.text_lower)
        }
    }

    fn matches_name(&self, loc_name: &str, leaf_name: &str) -> bool {
        if self.contains(loc_name) || self.contains(leaf_name) {
            return true;
        }
        if loc_name.contains('\\') {
            return self.contains(&loc_name.replace('\\', "/"));
        }
        false
    }
}

/// 使用预编译查询检查单个文件条目。
pub fn check_file_prepared(
    item: &Item, game: Option<&Arc<dyn Game>>, settings: &EngineSettings, pq: &PreparedQuery, task: &Task,
) -> Result<(Vec<Where>, usize)> {
    if !pq.matches_target(item) {
        return Ok((Vec::new(), 0));
    }
    let mut hits = Vec::new();
    let mut more = 0usize;
    let push = |w: Where, hits: &mut Vec<Where>, more: &mut usize| {
        if hits.len() < MAX_PER_FILE {
            hits.push(w);
        } else {
            *more += 1;
        }
    };
    if pq.target_only {
        push(Where::Name, &mut hits, &mut more);
        return Ok((hits, more));
    }
    if pq.names && pq.matches_name(&item.loc.name(), &item.name) {
        push(Where::Name, &mut hits, &mut more);
    }
    let missing = item.tag.origin.as_ref().is_some_and(|o| o.missing);
    if missing || !(pq.content || pq.hex) {
        return Ok((hits, more));
    }
    let small = item.size <= MAX_BYTES || item.size == 0;
    let mut used_search_text = false;
    if pq.content
        && let Some(g) = game
        && !matches!(item.tag.media, Media::Image | Media::Audio | Media::Video | Media::Binary)
    {
        task.check()?;
        if let Some(lines) = g.search_text(item, settings, task)? {
            used_search_text = true;
            for (line, text) in lines.iter().enumerate() {
                if crate::text::is_tool_comment(text) {
                    continue;
                }
                if pq.contains(text) {
                    push(Where::Line { line, text: crate::text::truncate(text.trim(), 160) }, &mut hits, &mut more);
                }
            }
        }
    }
    let need_hex = pq.hex_pattern.is_some();
    let need_raw_text = !used_search_text && (!pq.patterns.is_empty() || pq.bytes_regex.is_some());
    if (need_hex || need_raw_text) && small {
        task.check()?;
        let bytes = item.loc.read()?;
        if bytes.len() as u64 <= MAX_BYTES {
            if let Some((form, pat)) = &pq.hex_pattern {
                let (at, extra) = find_bytes(&bytes, pat, false, MAX_PER_FILE);
                more += extra;
                for offset in at {
                    push(Where::Offset { offset: offset as u64, form: form.clone() }, &mut hits, &mut more);
                }
            }
            if need_raw_text {
                for (form, pat, kind) in &pq.patterns {
                    let (at, extra) = match kind {
                        MatchKind::Exact => find_bytes(&bytes, pat, false, MAX_PER_FILE),
                        MatchKind::Utf8Fold => find_bytes(&bytes, pat, true, MAX_PER_FILE),
                        MatchKind::Utf16LeFold => find_utf16le(&bytes, pat, true, MAX_PER_FILE),
                    };
                    more += extra;
                    for offset in at {
                        push(Where::Offset { offset: offset as u64, form: form.clone() }, &mut hits, &mut more);
                    }
                }
                if let Some(bre) = &pq.bytes_regex {
                    let mut matched_lines = false;
                    if !matches!(item.tag.media, Media::Image | Media::Audio | Media::Video | Media::Binary)
                        && let Some(re) = &pq.text_regex
                        && let Ok(text) = std::str::from_utf8(&bytes)
                    {
                        matched_lines = true;
                        for (line, line_text) in text.lines().enumerate() {
                            if re.is_match(line_text) {
                                push(Where::Line { line, text: crate::text::truncate(line_text.trim(), 160) }, &mut hits, &mut more);
                            }
                        }
                    }
                    if !matched_lines {
                        let form = tr!("正则", "regex").to_owned();
                        for m in bre.find_iter(&bytes) {
                            if hits.len() < MAX_PER_FILE {
                                hits.push(Where::Offset { offset: m.start() as u64, form: form.clone() });
                            } else {
                                more += 1;
                            }
                        }
                    }
                }
            }
        }
    }
    Ok((hits, more))
}

#[must_use]
pub fn is_container(item: &Item) -> bool {
    matches!(item.kind, ItemKind::Dir | ItemKind::Archive | ItemKind::Group)
}

#[must_use]
pub fn is_openable_file(item: &Item) -> bool {
    item.kind == ItemKind::File && item.loc.engine_is_container()
}

/// 返回游戏的默认搜索起点（根目录；若 workplace 位于根目录外或被虚拟视图隐藏则一并加入）。
#[must_use]
pub fn starts(game: &Arc<dyn Game>, virtual_paths: bool) -> Vec<Start> {
    let root = game.root().to_path_buf();
    let dir = |p: &PathBuf| Item {
        name: p.display().to_string(),
        kind: ItemKind::Dir,
        size: 0,
        count: None,
        time: 0,
        loc: Loc::Path(p.clone()),
        tag: Tag::default(),
    };
    let mut out = vec![Start { item: dir(&root), chain: vec![root.display().to_string()] }];
    let work = game.work();
    if (virtual_paths || !work.starts_with(&root)) && work.is_dir() {
        out.push(Start { item: dir(&work), chain: vec![work.display().to_string()] });
    }
    out
}

/// 返回非游戏普通目录的默认搜索起点。
#[must_use]
pub fn dir_starts(dir: &Path) -> Vec<Start> {
    let p = dir.to_path_buf();
    let item = Item { name: p.display().to_string(), kind: ItemKind::Dir, size: 0, count: None, time: 0, loc: Loc::Path(p.clone()), tag: Tag::default() };
    vec![Start { item, chain: vec![p.display().to_string()] }]
}

/// CLI `vnab search` 使用的默认目录 / 容器列举器。
pub fn list_loc(loc: &Loc, game: Option<&Arc<dyn Game>>, es: &EngineSettings, task: &Task) -> Result<Vec<Item>> {
    match loc {
        Loc::Engine(_) => {
            let Some(g) = game else { return Ok(Vec::new()) };
            g.children_task(loc, es, task)
        }
        Loc::Path(p) => {
            if let Some(g) = game
                && p.starts_with(g.root())
                && !p.starts_with(g.work())
            {
                return g.children_task(loc, es, task);
            }
            let mut items = Vec::new();
            for entry in std::fs::read_dir(p)? {
                let entry = entry?;
                let path = entry.path();
                let meta = entry.metadata()?;
                let name = entry.file_name().to_string_lossy().into_owned();
                let kind = if meta.is_dir() { ItemKind::Dir } else { ItemKind::File };
                let time = meta.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| d.as_secs() as i64);
                items.push(Item { name, kind, size: if meta.is_dir() { 0 } else { meta.len() }, count: None, time, loc: Loc::Path(path), tag: Tag::default() });
            }
            let is_dir = |k: ItemKind| matches!(k, ItemKind::Dir | ItemKind::Archive | ItemKind::Group);
            items.sort_by(|a, b| is_dir(a.kind).cmp(&is_dir(b.kind)).reverse().then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase())));
            Ok(items)
        }
    }
}

/// 刷出连续一批符合目标过滤的普通文件：`batch.len() > 1` 时用 rayon 并行检索，
/// 同时保持严格 DFS 结果顺序并将命中流式回调给 `found`。返回 `Ok(true)` 表示已达命中文件上限。
#[allow(clippy::too_many_arguments)]
fn flush_file_batch(
    batch: &mut Vec<(Item, Vec<String>)>, game: Option<&Arc<dyn Game>>, es: &EngineSettings, pq: &PreparedQuery, limit: Option<usize>, progress: &Progress,
    task: &Task, found: &dyn Fn(FileHits),
) -> Result<bool> {
    if limit.is_some_and(|max| progress.found.load(Ordering::Relaxed) >= max as u64) {
        batch.clear();
        return Ok(true);
    }
    if batch.is_empty() {
        return Ok(false);
    }
    if batch.len() == 1 {
        if let Some((item, chain)) = batch.pop() {
            task.check()?;
            let shown = item.loc.name();
            if let Ok(mut cur) = progress.current.lock() {
                cur.clone_from(&shown);
            }
            let r = task.each(&shown, || check_file_prepared(&item, game, es, pq, task))?;
            progress.files.fetch_add(1, Ordering::Relaxed);
            if let Some((hits, more)) = r.filter(|(h, _)| !h.is_empty()) {
                let n = progress.found.fetch_add(1, Ordering::Relaxed) + 1;
                found(FileHits { chain, shown, key: item.loc.key(), hits, more });
                if limit.is_some_and(|max| n >= max as u64) {
                    return Ok(true);
                }
            }
        }
        return Ok(false);
    }
    task.check()?;
    let items = std::mem::take(batch);
    let results: Vec<std::result::Result<Option<FileHits>, crate::Cancelled>> = items
        .into_par_iter()
        .map(|(item, chain)| {
            task.check()?;
            let shown = item.loc.name();
            if let Ok(mut cur) = progress.current.try_lock() {
                cur.clone_from(&shown);
            }
            let r = task.each(&shown, || check_file_prepared(&item, game, es, pq, task))?;
            progress.files.fetch_add(1, Ordering::Relaxed);
            Ok(r.filter(|(h, _)| !h.is_empty()).map(|(hits, more)| FileHits { chain, shown, key: item.loc.key(), hits, more }))
        })
        .collect();
    for res in results {
        let hit = res?;
        if let Some(fh) = hit {
            let n = progress.found.fetch_add(1, Ordering::Relaxed) + 1;
            found(fh);
            if limit.is_some_and(|max| n >= max as u64) {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

/// 由调用方提供列举器驱动的通用搜索遍历器（GUI 与 CLI 共用）。
#[allow(clippy::too_many_arguments)]
pub fn run_with_lister(
    starts: Vec<Start>, game: Option<Arc<dyn Game>>, es: &EngineSettings, q: &Query, progress: &Progress, task: &Task,
    list_fn: &dyn Fn(&Loc) -> Result<Vec<Item>>, found: &dyn Fn(FileHits),
) -> Result<()> {
    let read = match setting_str(es, "read_encoding", "") {
        "" => None,
        s => Some(Codepage::parse(s).with_context(|| trf!("设置中的读取编码无效：{s}", "Invalid read_encoding setting: {s}"))?),
    };
    let pq = PreparedQuery::try_new(q, read)?;
    let limit = q.limit;
    if limit == Some(0) {
        return Ok(());
    }
    let mut stack: Vec<(Item, Vec<String>)> = starts.into_iter().rev().map(|s| (s.item, s.chain)).collect();
    let mut batch: Vec<(Item, Vec<String>)> = Vec::with_capacity(PAR_FILE_BATCH);
    let mut expanded = std::collections::HashSet::new();
    let mut files = std::collections::HashSet::new();
    // Content-only queries share work across aliases. Name queries must still
    // inspect genuinely different labels, even when their object identity agrees.
    let file_identity = |item: &Item| (item.loc.key(), q.names.then(|| (item.name.clone(), item.loc.name())));
    while let Some((item, chain)) = stack.pop() {
        task.check()?;
        if is_container(&item) {
            if !expanded.insert(item.loc.key()) {
                continue;
            }
            if flush_file_batch(&mut batch, game.as_ref(), es, &pq, limit, progress, task, found)? {
                return Ok(());
            }
            if let Some(children) = task.each(item.loc.name(), || list_fn(&item.loc))? {
                for c in children.into_iter().rev() {
                    let mut ch = chain.clone();
                    ch.push(c.name.clone());
                    stack.push((c, ch));
                }
            }
            continue;
        }
        if is_openable_file(&item) {
            if flush_file_batch(&mut batch, game.as_ref(), es, &pq, limit, progress, task, found)? {
                return Ok(());
            }
            if expanded.insert(item.loc.key())
                && let Some(children) = task.each(item.loc.name(), || list_fn(&item.loc))?
            {
                for c in children.into_iter().rev() {
                    let mut ch = chain.clone();
                    ch.push(c.name.clone());
                    stack.push((c, ch));
                }
            }
            if pq.matches_target(&item) && files.insert(file_identity(&item)) {
                batch.push((item, chain));
                if flush_file_batch(&mut batch, game.as_ref(), es, &pq, limit, progress, task, found)? {
                    return Ok(());
                }
            }
            continue;
        }
        if !pq.matches_target(&item) || !files.insert(file_identity(&item)) {
            continue;
        }
        batch.push((item, chain));
        if batch.len() >= PAR_FILE_BATCH && flush_file_batch(&mut batch, game.as_ref(), es, &pq, limit, progress, task, found)? {
            return Ok(());
        }
    }
    let _ = flush_file_batch(&mut batch, game.as_ref(), es, &pq, limit, progress, task, found)?;
    Ok(())
}

/// 使用 [`list_loc`] 的 CLI `vnab search` 便捷入口。
pub fn run_default(
    starts: Vec<Start>, game: Option<Arc<dyn Game>>, es: &EngineSettings, q: &Query, progress: &Progress, task: &Task, found: &dyn Fn(FileHits),
) -> Result<()> {
    let g_ref = game.clone();
    run_with_lister(starts, game, es, q, progress, task, &|loc| list_loc(loc, g_ref.as_ref(), es, task), found)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;
    use std::any::Any;
    use std::sync::atomic::AtomicUsize;

    use crate::browse::{Content, Edit, EngineLoc, Tool};
    use crate::engine::{Engine, MenuEntry, Support};

    #[test]
    fn simd_find_bytes_and_utf16le_exact_and_folded() {
        assert_eq!(find_bytes(b"abcABCabc", b"abc", true, 10), (vec![0, 3, 6], 0));
        assert_eq!(find_bytes(b"abcABCabc", b"abc", false, 10), (vec![0, 6], 0));
        assert_eq!(find_bytes(b"aaaaa", b"aa", false, 1), (vec![0], 1));
        assert_eq!(find_bytes(b"z1a1b A1B x1a1B", b"a1b", true, 10), (vec![2, 6, 12], 0));
        assert_eq!(find_bytes(b"z1a1b A1B x1a1B", b"a1b", true, 2), (vec![2, 6], 1));
        assert_eq!(find_bytes_first(b"xxA1Byy", b"a1b", true), Some(2));
        assert_eq!(find_bytes_first(b"xxAbCyy", b"abc", true), Some(2));
        assert_eq!(find_bytes_first(b"hello", b"", true), None);

        let w = |s: &str| -> Vec<u8> { s.encode_utf16().flat_map(u16::to_le_bytes).collect() };
        assert_eq!(find_utf16le(&w("xxHP回復yyhp回復"), &w("hp回復"), true, 10), (vec![4, 16], 0));
        assert_eq!(find_utf16le(&w("xxHP回復yyhp回復"), &w("hp回復"), true, 1), (vec![4], 1));
        assert_eq!(find_utf16le(&w("AbCabc"), &w("abc"), true, 10), (vec![0, 6], 0));
        assert_eq!(find_utf16le(&w("愰"), &w("䄰"), true, 10), (vec![], 0));
        assert_eq!(find_utf16le_first(&w("xxHP回復"), &w("hp回復"), true), Some(4));
        assert_eq!(find_utf16le_first(&w("xxAbC"), &w("abc"), true), Some(4));
    }

    struct CountingLoc {
        name: String,
        bytes: Vec<u8>,
        reads: Arc<AtomicUsize>,
    }

    impl EngineLoc for CountingLoc {
        fn key(&self) -> String {
            self.name.clone()
        }
        fn name(&self) -> String {
            self.name.clone()
        }
        fn file_name(&self) -> String {
            self.name.clone()
        }
        fn is_container(&self) -> bool {
            false
        }
        fn game_root(&self) -> Option<PathBuf> {
            None
        }
        fn read(&self) -> Result<Vec<u8>> {
            self.reads.fetch_add(1, Ordering::Relaxed);
            Ok(self.bytes.clone())
        }
        fn as_any(&self) -> &dyn Any {
            self
        }
    }

    struct DummyEngine;
    impl Engine for DummyEngine {
        fn id(&self) -> &'static str {
            "dummy-search-test"
        }
        fn name(&self) -> &'static str {
            "Dummy"
        }
        fn description(&self) -> String {
            String::new()
        }
        fn layout_evidence(&self, _: &Path) -> Result<Option<String>> {
            Ok(None)
        }
        fn open(&self, _: &Path) -> Result<Arc<dyn Game>> {
            bail!("unused")
        }
        fn support(&self) -> Support {
            Support::default()
        }
        fn run(&self, _: &[String], _: &Task) -> Result<()> {
            Ok(())
        }
        fn help(&self) -> String {
            String::new()
        }
        fn menu(&self) -> Vec<MenuEntry> {
            Vec::new()
        }
    }
    static DUMMY_ENGINE: DummyEngine = DummyEngine;

    struct DummyGame {
        root: PathBuf,
        lines: Option<Vec<String>>,
    }

    impl Game for DummyGame {
        fn engine(&self) -> &'static dyn Engine {
            &DUMMY_ENGINE
        }
        fn root(&self) -> &Path {
            &self.root
        }
        fn children(&self, _: &Loc, _: &EngineSettings) -> Result<Vec<Item>> {
            Ok(Vec::new())
        }
        fn is_archive(&self, _: &Path) -> bool {
            false
        }
        fn load(&self, _: &Loc, _: &EngineSettings, _: &Task) -> Result<Content> {
            bail!("unused")
        }
        fn tools(&self, _: &EngineSettings) -> Vec<Tool> {
            Vec::new()
        }
        fn search_text(&self, _: &Item, _: &EngineSettings, _: &Task) -> Result<Option<Vec<String>>> {
            Ok(self.lines.clone())
        }
        fn rebuild(&self, _: &Edit, _: &str, _: &EngineSettings, _: &Task) -> Result<String> {
            bail!("unused")
        }
    }

    #[test]
    fn search_text_avoids_redundant_loc_read_unless_hex_requested() {
        let reads = Arc::new(AtomicUsize::new(0));
        let loc = Loc::Engine(Arc::new(CountingLoc { name: "script.txt".into(), bytes: vec![0xDE, 0xAD, b'h', b'i'], reads: reads.clone() }));
        let item = Item { name: "script.txt".into(), kind: ItemKind::File, size: 4, count: None, time: 0, loc, tag: Tag::media(Media::Text) };
        let game: Arc<dyn Game> = Arc::new(DummyGame { root: PathBuf::from("."), lines: Some(vec!["hello world".into()]) });
        let es = EngineSettings::new();
        let task = Task::silent();

        // 非十六进制文本搜索：`search_text` 有结果时不得再调用 `loc.read()`。
        let pq = PreparedQuery::try_new(&Query { text: "hello".into(), names: false, content: true, hex: false, ..Query::default() }, None).unwrap();
        let (hits, _) = check_file_prepared(&item, Some(&game), &es, &pq, &task).unwrap();
        assert_eq!(hits.len(), 1);
        assert!(matches!(&hits[0], Where::Line { line: 0, .. }));
        assert_eq!(reads.load(Ordering::Relaxed), 0);

        // 十六进制搜索：必须调用 `loc.read()` 以定位原始字节偏移。
        let pq_hex = PreparedQuery::try_new(&Query { text: "DE AD".into(), names: false, content: true, hex: true, ..Query::default() }, None).unwrap();
        let (hits, _) = check_file_prepared(&item, Some(&game), &es, &pq_hex, &task).unwrap();
        assert!(hits.iter().any(|h| matches!(h, Where::Offset { offset: 0, .. })));
        assert_eq!(reads.load(Ordering::Relaxed), 1);

        // `search_text` 返回 `None` 时，回退至 `loc.read()` 扫描原始字节。
        let game_none: Arc<dyn Game> = Arc::new(DummyGame { root: PathBuf::from("."), lines: None });
        let pq_raw = PreparedQuery::try_new(&Query { text: "hi".into(), names: false, content: true, hex: false, ..Query::default() }, None).unwrap();
        let (hits, _) = check_file_prepared(&item, Some(&game_none), &es, &pq_raw, &task).unwrap();
        assert!(hits.iter().any(|h| matches!(h, Where::Offset { offset: 2, form } if form == "UTF-8")));
        assert_eq!(reads.load(Ordering::Relaxed), 2);
    }

    #[test]
    fn aliased_objects_are_searched_once_after_target_filtering() {
        let reads = Arc::new(AtomicUsize::new(0));
        let loc = Loc::Engine(Arc::new(CountingLoc { name: "script.txt".into(), bytes: b"needle".to_vec(), reads: reads.clone() }));
        let item = |name: &str| Item { name: name.into(), kind: ItemKind::File, size: 6, count: None, time: 0, loc: loc.clone(), tag: Tag::media(Media::Text) };
        for target in ["", "matching-view"] {
            let query = Query { text: "needle".into(), names: false, content: true, target: target.into(), target_regex: false, ..Query::default() };
            let progress = Progress::default();
            let hits = std::sync::Mutex::new(Vec::new());
            let starts = [item("all-objects"), item("matching-view"), item("matching-view")].into_iter().map(|item| Start { item, chain: vec![] }).collect();
            reads.store(0, Ordering::Relaxed);
            run_with_lister(starts, None, &EngineSettings::new(), &query, &progress, &Task::silent(), &|_| Ok(vec![]), &|hit| hits.lock().unwrap().push(hit))
                .unwrap();
            assert_eq!(hits.into_inner().unwrap().len(), 1);
            assert_eq!(reads.load(Ordering::Relaxed), 1);
            assert_eq!(progress.files.load(Ordering::Relaxed), 1);
            assert_eq!(progress.found.load(Ordering::Relaxed), 1);
        }
    }

    #[test]
    fn a_later_object_alias_can_still_match_a_name_query() {
        let reads = Arc::new(AtomicUsize::new(0));
        let loc = Loc::Engine(Arc::new(CountingLoc { name: "script.txt".into(), bytes: b"needle".to_vec(), reads: reads.clone() }));
        let starts = ["all-objects", "matching-view", "matching-view"]
            .into_iter()
            .map(|name| Start {
                item: Item { name: name.into(), kind: ItemKind::File, size: 6, count: None, time: 0, loc: loc.clone(), tag: Tag::media(Media::Text) },
                chain: vec![],
            })
            .collect();
        let query = Query { text: "matching-view".into(), names: true, content: false, ..Query::default() };
        let hits = std::sync::Mutex::new(Vec::new());
        run_with_lister(starts, None, &EngineSettings::new(), &query, &Progress::default(), &Task::silent(), &|_| Ok(vec![]), &|hit| {
            hits.lock().unwrap().push(hit)
        })
        .unwrap();
        assert_eq!(hits.into_inner().unwrap().len(), 1);
        assert_eq!(reads.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn parallel_run_with_lister_is_deterministic_and_cancellable() {
        let dir = std::env::temp_dir().join(format!("vnab-search-par-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        for i in 0..80 {
            let content = if i % 4 == 0 { format!("needle-{i:03}") } else { format!("other-{i:03}") };
            std::fs::write(dir.join(format!("f_{i:03}.txt")), content).unwrap();
        }
        let q = Query { text: "needle".into(), names: false, content: true, ..Query::default() };
        let es = EngineSettings::new();
        let progress = Progress::default();
        let task = Task::silent();
        let found_names = std::sync::Mutex::new(Vec::new());
        run_default(dir_starts(&dir), None, &es, &q, &progress, &task, &|fh| {
            found_names.lock().unwrap().push(fh.chain.last().cloned().unwrap_or_default());
        })
        .unwrap();
        let names = found_names.into_inner().unwrap();
        let expected: Vec<String> = (0..80).filter(|i| i % 4 == 0).map(|i| format!("f_{i:03}.txt")).collect();
        assert_eq!(names, expected);
        assert_eq!(progress.files.load(Ordering::Relaxed), 80);
        assert_eq!(progress.found.load(Ordering::Relaxed), expected.len() as u64);

        let cancelled = Task::silent();
        cancelled.cancel();
        let progress2 = Progress::default();
        assert!(run_default(dir_starts(&dir), None, &es, &q, &progress2, &cancelled, &|_| {}).is_err());

        let _ = std::fs::remove_dir_all(&dir);
    }
}
