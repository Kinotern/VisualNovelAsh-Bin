//! exe 里写死的文件名。
//!
//! - [`image`]：32 位 PE 的静态视图（节、导入表、反汇编、函数边界、RTTI）。
//! - [`names`]：从代码里读出被当文件名用的字符串（流到读取函数的），给 [`read`] 用。
//! - [`find_name`] / [`describe`]：只在字节里找一个给定的名字（params 核对用）。
//!
//! [`read`] 读一组引擎程序，结果供虚拟路径视图标“exe 硬编码”、悬停说明用。不写死地址。

#[cfg(test)]
mod fake;
pub mod image;
pub mod names;
pub use vnab_core::unpack;

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use anyhow::Result;
use rayon::prelude::*;

/// 一个引擎程序：文件、内容，和引擎映像在文件里的起点（加了壳、本体附在外壳各段之后时不是 0）。
pub struct Program {
    pub path: PathBuf,
    pub bytes: Vec<u8>,
    pub at: usize,
}

/// 程序里读出的一个写死的文件名（或一个读不出的程序的说明）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hard {
    /// 列表里显示的名字：完整的名字、部分名字（算不出的段是 `…`），或“读不出”的说明。
    pub name: String,
    /// 用来对游戏里文件的路径：完整的名字，或部分名字最后已知的那段路径；对不了的是 None。
    pub path: Option<String>,
    /// 悬停说明（哪个程序、字符串在哪、交给了哪个读取函数）。
    pub detail: String,
    /// 整个名字都算出来了。
    pub complete: bool,
    /// 这一项不是文件名，是“这个程序读不出”的说明。
    pub unreadable: bool,
}

impl Hard {
    /// 游戏里找不到时列成“缺失”的占位：只有整个名字都算出来的才列（部分名字只按已知的尾段对游戏里的文件，
    /// 对不上不列；“读不出”的说明不是文件）。
    #[must_use]
    pub fn missing_placeholder(&self) -> bool {
        self.complete && !self.unreadable
    }

    /// 读不出的程序的说明一项。
    #[must_use]
    pub fn unreadable(program: &Path, why: &str) -> Self {
        let file = program.file_name().map_or_else(|| program.display().to_string(), |n| n.to_string_lossy().into_owned());
        Hard {
            name: vnab_core::trf!("{file}（无法读取硬编码文件）", "{file} (hard-coded files unreadable)"),
            path: None,
            detail: vnab_core::trf!("{file} 静态分析无法读取：{why}", "{file} cannot be read statically: {why}"),
            complete: false,
            unreadable: true,
        }
    }
}

/// 游戏目录（只看这一层）里被压缩 / 加壳的 `.exe`（[`names::packed_file`] 或 [`unpack::detect`]）：
/// 认不出是不是引擎的程序时，拿它们交给 [`read`] 解壳分析或报“读不出”，不悄悄地什么也不列。
pub fn packed_programs(root: &Path) -> Result<Vec<Program>> {
    let mut out = Vec::new();
    for e in std::fs::read_dir(root).map_err(|e| anyhow::anyhow!("{}: {e}", root.display()))? {
        let p = e?.path();
        if !p.is_file() || !p.extension().is_some_and(|x| x.eq_ignore_ascii_case("exe")) {
            continue;
        }
        let bytes = std::fs::read(&p).map_err(|e| anyhow::anyhow!("{}: {e}", p.display()))?;
        if names::packed_file(&bytes).is_some() || unpack::detect(&bytes).is_some() {
            out.push(Program { path: p, bytes, at: 0 });
        }
    }
    out.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(out)
}

/// 引擎自带的 DLL：游戏目录（这一层）里、名字写在 `programs` 某个程序里的 `.dll`（引擎按名字加载的那些），接在后面一起读。
pub fn with_dlls(root: &Path, mut programs: Vec<Program>) -> Result<Vec<Program>> {
    let mut dlls = Vec::new();
    for e in std::fs::read_dir(root).map_err(|e| anyhow::anyhow!("{}: {e}", root.display()))? {
        let p = e?.path();
        if !p.is_file() || !p.extension().is_some_and(|x| x.eq_ignore_ascii_case("dll")) {
            continue;
        }
        let Some(name) = p.file_name().and_then(|n| n.to_str()).map(str::to_owned) else { continue };
        if programs.iter().any(|x| find_name(&x.bytes, &name).is_some()) {
            let bytes = std::fs::read(&p).map_err(|e| anyhow::anyhow!("{}: {e}", p.display()))?;
            dlls.push(Program { path: p, bytes, at: 0 });
        }
    }
    dlls.sort_by(|a, b| a.path.cmp(&b.path));
    programs.extend(dlls);
    Ok(programs)
}

/// 列表里有没有 `name` 这个文件（路径就是它，或路径的最后一段是它；不分大小写、`\` 和 `/` 一样）。
#[must_use]
pub fn covers(list: &[Hard], name: &str) -> bool {
    let norm = |s: &str| s.replace('/', "\\").to_lowercase();
    let n = norm(name);
    list.iter().filter_map(|h| h.path.as_deref()).map(norm).any(|p| p == n || p.ends_with(&format!("\\{n}")))
}

enum PreparedProg {
    Ready { eff_path: PathBuf, eff_at: usize, source_note: Option<String>, img: Box<image::Image> },
    Unreadable(Hard),
}

enum OptionedProg {
    Ready { eff_path: PathBuf, eff_at: usize, source_note: Option<String>, img: Box<image::Image>, opts: names::Options },
    Unreadable(Hard),
}

enum AnalyzedProg {
    Ready { eff_path: PathBuf, eff_at: usize, source_note: Option<String>, analysis: names::Analysis },
    Unreadable(Hard),
}

fn prepare_program(p: &Program) -> PreparedProg {
    let unreadable = |why: String| PreparedProg::Unreadable(Hard::unreadable(&p.path, &why));
    let mut eff_path = p.path.clone();
    let mut eff_at = p.at;
    let mut source_note: Option<String> = None;

    // 1. 若原 exe 旁边已有 <原名>.crack.exe（用户已解出），优先静态读取它并在依据中注明。
    let img = if let Some(crack) = unpack::sibling_crack_path(&p.path) {
        let crack_name = crack.file_name().map_or_else(|| crack.display().to_string(), |n| n.to_string_lossy().into_owned());
        match std::fs::read(&crack) {
            Ok(raw) => match image::Image::parse(raw) {
                Ok(img) => {
                    eff_path = crack;
                    eff_at = 0;
                    source_note = Some(vnab_core::trf!("（读取自 {crack_name}）", " (read from {crack_name})"));
                    img
                }
                Err(e) => return unreadable(format!("{crack_name}: {e:#}")),
            },
            Err(e) => return unreadable(format!("{crack_name}: {e}")),
        }
    } else if p.at == 0
        && let Some(packer) = unpack::detect(&p.bytes)
    {
        // 2. 识别出支持静态解壳的壳：在内存中解壳后再静态分析，绝不改盘、不执行代码。
        match unpack::unpack(&p.bytes) {
            Ok(unpacked) => match image::Image::parse(unpacked.bytes) {
                Ok(img) => {
                    source_note = Some(vnab_core::trf!("（解壳后：{}）", " (after unpacking: {})", packer.name));
                    img
                }
                Err(e) => {
                    return unreadable(vnab_core::trf!("解开 {} 壳后无法解析 PE：{e:#}", "cannot parse PE after unpacking {}: {e:#}", packer.name));
                }
            },
            Err(e) => {
                return unreadable(vnab_core::trf!(
                    "exe 加了 {} 壳，静态解壳失败：{e:#}",
                    "the exe is packed with {} and static unpacking failed: {e:#}",
                    packer.name
                ));
            }
        }
    } else {
        let Some(slice) = p.bytes.get(p.at..) else {
            return unreadable(vnab_core::trf!(
                "程序偏移 0x{:X} 超出文件长度（{} B）",
                "program offset 0x{:X} exceeds file length ({} B)",
                p.at,
                p.bytes.len()
            ));
        };
        match image::Image::parse(slice.to_vec()) {
            Ok(img) => img,
            Err(e) => return unreadable(format!("{e:#}")),
        }
    };

    if let Some(why) = names::packed(&img) {
        return unreadable(vnab_core::trf!("exe 经过压缩，无法静态读取（{why}）", "the exe is packed ({why})"));
    }
    PreparedProg::Ready { eff_path, eff_at, source_note, img: Box::new(img) }
}

/// 读一组引擎程序里写死的文件名（同一个名字取排在前的程序的那处）。`options` 给每个程序的分析设置（引擎认出的
/// 读取函数等）。若原 exe 旁已有 `<原名>.crack.exe`，优先读它并在依据里注明；若识别出支持的壳（MPRESS / SdWrap /
/// Enigma / SteamStub），则在内存中静态解壳后分析并在依据里注明“解壳后”；解不了或不是 32 位程序时列一项说明“读不出”。
pub fn read(programs: &[Program], options: impl Fn(&image::Image) -> Result<names::Options>) -> Result<Vec<Hard>> {
    if programs.is_empty() {
        return Ok(Vec::new());
    }
    // 1. 静态解壳 + PE 解析 + 加壳检测（多程序并行）。
    let prepared: Vec<PreparedProg> =
        if programs.len() > 1 { programs.par_iter().map(prepare_program).collect() } else { programs.iter().map(prepare_program).collect() };

    // 2. 在调用方线程构造分析选项（保持 `options` 签名无需 `+ Sync`）。
    let mut ready_count = 0usize;
    let mut optioned: Vec<OptionedProg> = Vec::with_capacity(prepared.len());
    for (p, item) in programs.iter().zip(prepared) {
        match item {
            PreparedProg::Unreadable(h) => optioned.push(OptionedProg::Unreadable(h)),
            PreparedProg::Ready { eff_path, eff_at, source_note, img } => match options(&img) {
                Ok(opts) => {
                    ready_count += 1;
                    optioned.push(OptionedProg::Ready { eff_path, eff_at, source_note, img, opts });
                }
                Err(e) => optioned.push(OptionedProg::Unreadable(Hard::unreadable(&p.path, &format!("{e:#}")))),
            },
        }
    }

    // 3. 静态数据流分析（多程序并行）。
    let run_one = |item: OptionedProg| -> Result<AnalyzedProg> {
        match item {
            OptionedProg::Unreadable(h) => Ok(AnalyzedProg::Unreadable(h)),
            OptionedProg::Ready { eff_path, eff_at, source_note, img, opts } => {
                let analysis = names::analyze(&img, &opts)?;
                Ok(AnalyzedProg::Ready { eff_path, eff_at, source_note, analysis })
            }
        }
    };
    let analyzed: Vec<AnalyzedProg> = if ready_count > 1 {
        optioned.into_par_iter().map(run_one).collect::<Result<Vec<_>>>()?
    } else {
        optioned.into_iter().map(run_one).collect::<Result<Vec<_>>>()?
    };

    // 4. 按原程序次序合并与去重（排在前的优先）。
    let mut out: Vec<Hard> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    for item in analyzed {
        match item {
            AnalyzedProg::Unreadable(h) => {
                seen.insert(h.name.to_ascii_lowercase());
                out.push(h);
            }
            AnalyzedProg::Ready { eff_path, eff_at, source_note, analysis } => {
                for f in analysis.found {
                    let key = f.name.to_ascii_lowercase();
                    if !seen.insert(key) {
                        continue;
                    }
                    let path = if f.complete { Some(f.name.clone()) } else { f.tail.clone() };
                    let mut detail = f.detail(&eff_path, eff_at);
                    if let Some(note) = &source_note {
                        detail += note;
                    }
                    if !f.complete {
                        detail += &match &path {
                            Some(t) => {
                                vnab_core::trf!("；部分名字，按已知的最后一段 {t} 对游戏里的文件", "; a partial name, matched by its known last part {t}")
                            }
                            None => vnab_core::tr!("；部分名字，对不了游戏里的文件", "; a partial name that cannot be matched to a game file").to_owned(),
                        };
                    }
                    out.push(Hard { name: f.name, path, detail, complete: f.complete, unreadable: false });
                }
            }
        }
    }
    Ok(out)
}

/// 名字在 exe 里的一处。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hit {
    /// 文件里的偏移。
    pub offset: usize,
    /// 写法：`ASCII` 或 `UTF-16LE`。
    pub form: &'static str,
}

/// 在 exe 的字节里找 `name`（ASCII 字母不分大小写；ASCII 和 UTF-16LE 两种写法都找），要求前后不是名字里能有的字符
/// （字母、数字、`_`、`.`），免得 `xstartup.tjs` 也算。只认 ASCII 的名字；找不到给 None。
#[must_use]
pub fn find_name(exe: &[u8], name: &str) -> Option<Hit> {
    if name.is_empty() || !name.is_ascii() {
        return None;
    }
    let word = |b: u8| b.is_ascii_alphanumeric() || b == b'_' || b == b'.';
    let n = name.as_bytes();
    let mut pos = 0usize;
    while pos + n.len() <= exe.len() {
        let Some(rel) = vnab_core::search::find_bytes_first(&exe[pos..], n, true) else {
            break;
        };
        let i = pos + rel;
        if !i.checked_sub(1).and_then(|j| exe.get(j)).is_some_and(|&b| word(b)) && !exe.get(i + n.len()).is_some_and(|&b| word(b)) {
            return Some(Hit { offset: i, form: "ASCII" });
        }
        pos = i + 1;
    }
    let wide: Vec<u8> = n.iter().flat_map(|&b| [b, 0]).collect();
    let mut pos = 0usize;
    while pos + wide.len() <= exe.len() {
        let Some(rel) = vnab_core::search::find_utf16le_first(&exe[pos..], &wide, true) else {
            break;
        };
        let i = pos + rel;
        if !i.checked_sub(2).and_then(|j| exe.get(j..j + 2)).is_some_and(|c| c[1] == 0 && word(c[0]))
            && !exe.get(i + wide.len()..i + wide.len() + 2).is_some_and(|c| c[1] == 0 && word(c[0]))
        {
            return Some(Hit { offset: i, form: "UTF-16LE" });
        }
        pos = i + 1;
    }
    None
}

/// 悬停说明：`<exe 名> 偏移 0x1A2B3C 处的 UTF-16LE 字符串 — <依据>`。
#[must_use]
pub fn describe(exe: &Path, hit: &Hit, basis: &str) -> String {
    let file = exe.file_name().map_or_else(|| exe.display().to_string(), |n| n.to_string_lossy().into_owned());
    let (offset, form) = (hit.offset, hit.form);
    let at = if vnab_core::i18n::zh() {
        format!("{file} 偏移 0x{offset:X} 处的 {form} 字符串")
    } else {
        format!("{form} string at offset 0x{offset:X} of {file}")
    };
    if basis.is_empty() { at } else { format!("{at} — {basis}") }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    #[test]
    fn names_in_both_forms_with_word_edges() {
        let mut exe = b"\0\0xstartup.tjs\0 Startup.TJS\0".to_vec();
        assert_eq!(find_name(&exe, "startup.tjs"), Some(Hit { offset: 16, form: "ASCII" }));
        exe = b"\0\0x\0s\0c\0.\0t\0j\0s\0\0\0s\0c\0.\0t\0j\0s\0\0\0".to_vec();
        assert_eq!(find_name(&exe, "sc.tjs"), Some(Hit { offset: 18, form: "UTF-16LE" }));
        assert_eq!(find_name(b"nothing", "sc.tjs"), None);
        assert_eq!(find_name(b"abc", ""), None);
    }

    #[test]
    fn read_parallel_multiple_programs_preserves_order_and_dedup() {
        let p1 = Program {
            path: PathBuf::from("a.exe"),
            bytes: fake::exe(&[fake::Call::open("shared.dat", false, 3), fake::Call::open("only_a.txt", false, 3)], &[]),
            at: 0,
        };
        let p2 = Program {
            path: PathBuf::from("b.dll"),
            bytes: fake::exe(&[fake::Call::open("SHARED.DAT", false, 3), fake::Call::open("only_b.txt", false, 3)], &[]),
            at: 0,
        };
        let list = read(&[p1, p2], |_| Ok(names::Options::default())).unwrap();
        let got: Vec<&str> = list.iter().map(|h| h.name.as_str()).collect();
        assert_eq!(got, ["shared.dat", "only_a.txt", "only_b.txt"]);
        assert!(list[0].detail.contains("a.exe"), "first program must win dedup: {}", list[0].detail);
        assert!(list[2].detail.contains("b.dll"), "second program detail: {}", list[2].detail);
    }
}
