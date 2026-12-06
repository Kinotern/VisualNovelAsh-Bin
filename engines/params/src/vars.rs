//! 游戏的主程序（原版 Start.exe）里写死、数据文件里没有的东西：脚本变量名表（`menu_result`、`prog_param00` …）和
//! finfo.ini 的布局。
//!
//! 主程序 = 游戏目录里同时含 `[SCR-PARAMS]`、`[SCR-MESSAGE]` 两个文件头字符串的 `.exe`（和识别引擎的依据相同），不看文件名。
//!
//! 变量名表：引擎按名字找编号的函数（如 `0x473F70`、`0x486290`）依次查两张 `char*[]`——系统变量（第一项指向
//! `menu_result`）和本作变量，两张的项数是比较指令里的立即数，本作变量的编号 = 系统变量个数 + 下标。这里定位这个函数：
//! 读取第一张表的 `mov r, [表 + r*4]`，后面读取第二张表的同样的指令，各自循环的 `cmp` 上限，以及 `下标 + 系统变量个数`
//! 那条 `lea` / `add`；上限为立即数或先存入局部变量的写法均已核对。
//! 主程序里找不到这个函数就报错，不按“像指针数组”去认。

use std::collections::HashMap;
use std::path::Path;

use anyhow::{Context, Result, bail};

use crate::text::{self, Codepage};

#[derive(Debug, Clone, Default)]
pub struct Variables {
    /// 编号 → 名字。没有主程序时是空的。
    pub names: Vec<String>,
    /// 前多少个是引擎定义的系统变量，其余是本作的。
    pub system: usize,
    /// 预建的反汇编显示名表（与 `names` 等长，不唯一或非法的为 None），使 [`Self::display`] 为 O(1)。
    display_names: Vec<Option<String>>,
    /// 预建的唯一反汇编名 → 编号映射，使 [`Self::lookup`] 为 O(1)。
    by_name: HashMap<String, u16>,
}

impl PartialEq for Variables {
    fn eq(&self, other: &Self) -> bool {
        self.system == other.system && self.names == other.names
    }
}

impl Eq for Variables {}

/// finfo.ini 的布局（见 [`crate::save::finfo`]）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FinfoLayout {
    /// 扁平文件表（早期代际）。
    Flat,
    /// 目录树（BB14～18）。
    Tree,
}

/// 一个主程序。
pub struct Exe {
    pub path: std::path::PathBuf,
    pub bytes: Vec<u8>,
}

/// 判断单个 `.exe` 是否是这个引擎的主程序（只读这一份文件，避免扫整个目录）。
pub fn is_program(path: &Path) -> Result<bool> {
    if !(path.is_file() && path.extension().is_some_and(|x| x.eq_ignore_ascii_case("exe"))) {
        return Ok(false);
    }
    let bytes = crate::fsx::read(path)?;
    Ok(crate::engine::PE_MARKERS.iter().all(|m| find(&bytes, m).is_some()))
}

/// 游戏目录里的主程序（通常是 Start.exe，汉化版另有一个）。
pub fn programs(root: &Path) -> Result<Vec<Exe>> {
    let mut out = Vec::new();
    for path in crate::cmd::game::entries(root)? {
        if !(path.is_file() && path.extension().is_some_and(|x| x.eq_ignore_ascii_case("exe"))) {
            continue;
        }
        let bytes = crate::fsx::read(&path)?;
        if crate::engine::PE_MARKERS.iter().all(|m| find(&bytes, m).is_some()) {
            out.push(Exe { path, bytes });
        }
    }
    Ok(out)
}

/// 各主程序的 `f` 结果：都一样才算数。没有主程序时为 None；有一个读不出、或几个主程序不一致都报错。
fn agree_in<T: PartialEq>(programs: &[Exe], f: impl Fn(&Exe) -> Result<T>) -> Result<Option<T>> {
    let mut found: Option<(T, &Path)> = None;
    for exe in programs {
        let v = f(exe).with_context(|| exe.path.display().to_string())?;
        match &found {
            Some((old, first)) if *old != v => bail!(
                "{}",
                trf!(
                    "{} 和 {} 都是这个引擎的主程序，但里面写的不一样；把不用的那个移走",
                    "{} and {} are both main programs of this engine but disagree; move the unused one away",
                    first.display(),
                    exe.path.display()
                )
            ),
            Some(_) => {}
            None => found = Some((v, exe.path.as_path())),
        }
    }
    Ok(found.map(|(v, _)| v))
}

/// 各主程序的 `f` 结果：都一样才算数。没有主程序时为 None；有一个读不出、或几个主程序不一致都报错。
fn agree<T: PartialEq>(root: &Path, f: impl Fn(&Exe) -> Result<T>) -> Result<Option<T>> {
    let list = programs(root)?;
    agree_in(&list, f)
}

/// finfo.ini 的布局：主程序的类型信息里有 `CArchiverInfo::fileinfoFolder`（目录节点）的是目录树，
/// 只有 `CArchiverInfo::_list` 的是扁平表。
pub fn finfo_layout(root: &Path) -> Result<Option<FinfoLayout>> {
    agree(root, Exe::finfo_layout)
}

impl Exe {
    fn finfo_layout(&self) -> Result<FinfoLayout> {
        let has = |name: &[u8]| find(&self.bytes, name).is_some();
        match (has(b"VfileinfoFolder@CArchiverInfo@File@@"), has(b"V_list@CArchiverInfo@File@@")) {
            (true, false) => Ok(FinfoLayout::Tree),
            (false, true) => Ok(FinfoLayout::Flat),
            _ => bail!("{}", tr!("无法识别主程序的封包目录缓存（finfo.ini）是哪种布局", "cannot tell the finfo.ini layout from this program")),
        }
    }
}

impl Variables {
    /// 构造变量名表并预建 O(1) 的正反向查找索引。
    pub fn new(names: Vec<String>, system: usize) -> Self {
        let mut counts: HashMap<String, Option<u16>> = HashMap::with_capacity(names.len());
        let raw: Vec<Option<String>> = names
            .iter()
            .enumerate()
            .map(|(i, n)| {
                let shown = display_form(n)?;
                let slot = u16::try_from(i).ok()?;
                counts.entry(shown.clone()).and_modify(|e| *e = None).or_insert(Some(slot));
                Some(shown)
            })
            .collect();
        let by_name: HashMap<String, u16> = counts.into_iter().filter_map(|(k, v)| v.map(|i| (k, i))).collect();
        let display_names: Vec<Option<String>> =
            raw.into_iter().enumerate().map(|(i, s)| s.filter(|name| by_name.get(name) == u16::try_from(i).ok().as_ref())).collect();
        Self { names, system, display_names, by_name }
    }

    /// 从已读入的主程序列表提取变量名表（供移植导出复用，避免重复读 exe）。
    pub fn from_programs(programs: &[Exe]) -> Result<Self> {
        Ok(agree_in(programs, |exe| Self::from_exe(&exe.bytes))?.unwrap_or_default())
    }

    /// 游戏目录里主程序的变量名表；没有主程序时是空表。
    pub fn from_game(root: &Path) -> Result<Self> {
        Ok(agree(root, |exe| Self::from_exe(&exe.bytes))?.unwrap_or_default())
    }

    pub fn from_exe(exe: &[u8]) -> Result<Self> {
        let pe = Pe::parse(exe).context(tr!("不是 32 位 PE 程序", "not a 32-bit PE program"))?;
        let mut found: Option<Self> = None;
        for &(_, _, raw, size, code) in &pe.sections {
            let Some(text) = code.then(|| exe.get(raw as usize..(raw as usize).saturating_add(size as usize))).flatten() else { continue };
            let mut at = 0;
            while let Some(p) = next_load(text, at) {
                at = p + 1;
                let Some(v) = lookup_function(exe, &pe, text, p) else { continue };
                match &found {
                    Some(old) if *old != v => {
                        bail!("{}", tr!("找到了两张不同的变量名表", "found two different variable name tables"))
                    }
                    _ => found = Some(v),
                }
            }
        }
        found.context(tr!(
            "没找到引擎按名字查变量编号的函数（变量名表在哪里不确定）",
            "the engine's variable lookup function was not found (the variable name table cannot be located)"
        ))
    }

    pub fn name(&self, index: u16) -> Option<&str> {
        self.names.get(usize::from(index)).map(String::as_str).filter(|n| !n.is_empty())
    }

    /// 反汇编里的写法：空白换成 `_`；不唯一、含特殊字符或像 `v123` 时返回 None（改用 `v123`）。
    pub fn display(&self, index: u16) -> Option<String> {
        self.display_names.get(usize::from(index)).and_then(Clone::clone)
    }

    /// 反汇编写法 → 编号；只认唯一的名字。
    pub fn lookup(&self, shown: &str) -> Option<u16> {
        self.by_name.get(shown).copied()
    }
}

fn display_form(name: &str) -> Option<String> {
    let shown: String = name.chars().map(|c| if c.is_whitespace() { '_' } else { c }).collect();
    let special = shown.chars().any(|c| ",;=()[]{}\"'#@+-*/%&|^~<>!".contains(c));
    let numeric = shown.starts_with('v') && shown.len() > 1 && shown[1..].chars().all(|c| c.is_ascii_digit());
    let digit = shown.starts_with(|c: char| c.is_ascii_digit());
    (!shown.is_empty() && !special && !numeric && !digit).then_some(shown)
}

// ---------------------------------------------------------------- 定位查找函数

/// 函数体最多往后看多少字节（两个循环和末尾的返回都在里面）。
const SPAN: usize = 0x180;

/// `at` 起下一条 `mov r32, [disp32 + r32*4]`（8B /r，SIB：比例 4、没有基址）的位置。
fn next_load(code: &[u8], at: usize) -> Option<usize> {
    (at..code.len().saturating_sub(6)).find(|&p| code[p] == 0x8B && code[p + 1] & 0xC7 == 0x04 && code[p + 2] & 0xC7 == 0x85)
}

fn u32_at(b: &[u8], at: usize) -> Option<u32> {
    b.get(at..at + 4).map(|x| u32::from_le_bytes([x[0], x[1], x[2], x[3]]))
}

/// `p` 处读取的表的循环上限。
fn limit(code: &[u8], p: usize, end: usize) -> Option<usize> {
    // 发布版：循环尾 `inc r; cmp r, imm8 / imm32; jl`。
    for q in p + 7..end.min(p + 0x40).min(code.len().saturating_sub(8)) {
        let jl = |at: usize| code[at] == 0x7C || (code[at] == 0x0F && code[at + 1] == 0x8C);
        if code[q] == 0x83 && code[q + 1] >= 0xF8 && jl(q + 3) {
            return Some(usize::from(code[q + 2]));
        }
        if code[q] == 0x81 && code[q + 1] >= 0xF8 && q + 8 < code.len() && jl(q + 6) {
            return u32_at(code, q + 2).map(|n| n as usize);
        }
    }
    // 上限先存进局部变量：`mov [ebp-d], imm32 … cmp r, [ebp-d]; jge`，比较在读取前面。
    let cmp = (p.checked_sub(0x20)?..p).rev().find(|&q| code[q] == 0x3B && code[q + 1] & 0xC7 == 0x45 && code[q + 3] == 0x7D)?;
    let slot = code[cmp + 2];
    let mov = (cmp.checked_sub(0x40)?..cmp).rev().find(|&q| code[q] == 0xC7 && code[q + 1] == 0x45 && code[q + 2] == slot)?;
    u32_at(code, mov + 3).map(|n| n as usize)
}

/// 第二个循环命中时返回 `下标 + n`：`lea r, [r + n]` 或 `add r, n`。
fn adds(code: &[u8], from: usize, n: usize) -> bool {
    let end = (from + SPAN).min(code.len().saturating_sub(6));
    (from..end).any(|q| {
        let byte = usize::from(code[q + 2]) == n && n < 0x80;
        (code[q] == 0x8D && code[q + 1] & 0xC0 == 0x40 && code[q + 1] & 7 != 4 && byte)
            || (code[q] == 0x83 && (0xC0..=0xC7).contains(&code[q + 1]) && byte)
            || (code[q] == 0x8D && code[q + 1] & 0xC0 == 0x80 && code[q + 1] & 7 != 4 && u32_at(code, q + 2) == Some(n as u32))
            || (code[q] == 0x81 && (0xC0..=0xC7).contains(&code[q + 1]) && u32_at(code, q + 2) == Some(n as u32))
    })
}

/// `p` 处的读取是不是查找函数里的第一张表；是就读出两张表。
fn lookup_function(exe: &[u8], pe: &Pe, code: &[u8], p: usize) -> Option<Variables> {
    let first = u32_at(code, p + 3)?;
    let entry = |va: u32| -> Option<&[u8]> { c_string(exe, pe.va_to_offset(u32_at(exe, pe.va_to_offset(va)?)?)?) };
    if entry(first)? != b"menu_result" {
        return None;
    }
    let q = next_load(code, p + 1).filter(|&q| q - p < SPAN)?;
    let second = u32_at(code, q + 3)?;
    let (n1, n2) = (limit(code, p, q)?, limit(code, q, q + 0x40)?);
    // 第二张表紧跟在第一张后面（中间至多补齐到 16 字节的零）。
    let end = first.checked_add(u32::try_from(n1).ok()?.checked_mul(4)?)?;
    if n1 == 0 || second < end || second - end >= 16 || !adds(code, q, n1) {
        return None;
    }
    let mut names = Vec::with_capacity(n1 + n2);
    for (base, n) in [(first, n1), (second, n2)] {
        for i in 0..n {
            names.push(text::decode(entry(base.checked_add(i as u32 * 4)?)?, Codepage::Cp932));
        }
    }
    Some(Variables::new(names, n1))
}

fn c_string(exe: &[u8], offset: usize) -> Option<&[u8]> {
    let rest = exe.get(offset..)?;
    let end = rest.iter().position(|&b| b == 0)?;
    Some(&rest[..end])
}

fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len()).position(|w| w == needle)
}

/// 只够做地址换算的 PE 解析。
struct Pe {
    image_base: u32,
    /// (虚拟地址, 虚拟大小, 文件偏移, 文件大小, 是代码)
    sections: Vec<(u32, u32, u32, u32, bool)>,
}

impl Pe {
    fn parse(exe: &[u8]) -> Option<Self> {
        let u16_at = |o: usize| exe.get(o..o + 2).map(|b| u16::from_le_bytes([b[0], b[1]]));
        let u32_at = |o: usize| exe.get(o..o + 4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]));
        if exe.get(..2)? != b"MZ" {
            return None;
        }
        let pe = u32_at(0x3C)? as usize;
        // 机器类型 14C（32 位 x86）。
        if exe.get(pe..pe + 4)? != b"PE\0\0" || u16_at(pe + 4)? != 0x14C {
            return None;
        }
        let count = usize::from(u16_at(pe + 6)?);
        let optional = usize::from(u16_at(pe + 20)?);
        let image_base = u32_at(pe + 24 + 28)?;
        let table = pe + 24 + optional;
        let sections = (0..count)
            .map(|i| {
                let s = table + i * 40;
                Some((u32_at(s + 12)?, u32_at(s + 8)?, u32_at(s + 20)?, u32_at(s + 16)?, u32_at(s + 36)? & 0x2000_0000 != 0))
            })
            .collect::<Option<_>>()?;
        Some(Self { image_base, sections })
    }

    fn va_to_offset(&self, va: u32) -> Option<usize> {
        // 节表字段来自文件，一律按溢出检查（溢出的节当作不匹配）。
        let rva = va.checked_sub(self.image_base)?;
        self.sections
            .iter()
            .find(|&&(start, vsize, _, size, _)| rva >= start && rva - start < vsize.max(size))
            .and_then(|&(start, _, raw, size, _)| (rva - start < size).then(|| raw.checked_add(rva - start)).flatten().map(|o| o as usize))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BASE: u32 = 0x40_0000;
    /// 代码节：RVA 0x1000，文件 0x400；数据节：RVA 0x2000，文件 0x1000。
    const CODE: usize = 0x400;
    const DATA: usize = 0x1000;

    /// 造一个只有查找函数和两张表的 PE。`n1` 个系统变量、`n2` 个本作变量；`stack` 用“上限存进局部变量”的写法。
    fn exe(n1: u8, n2: u8, stack: bool, returned: u8) -> Vec<u8> {
        let mut b = vec![0u8; 0x3000];
        b[..2].copy_from_slice(b"MZ");
        b[0x3C] = 0x80;
        b[0x80..0x84].copy_from_slice(b"PE\0\0");
        b[0x84..0x86].copy_from_slice(&0x14Cu16.to_le_bytes());
        b[0x86] = 2;
        b[0x94] = 0xE0;
        b[0x80 + 24 + 28..0x80 + 24 + 32].copy_from_slice(&BASE.to_le_bytes());
        let table = 0x80 + 24 + 0xE0;
        for (i, (va, raw, size, flags)) in [(0x1000u32, CODE as u32, 0xC00u32, 0x2000_0000u32), (0x2000, DATA as u32, 0x1000, 0)].into_iter().enumerate() {
            let s = table + i * 40;
            for (o, v) in [(8, size), (12, va), (16, size), (20, raw), (36, flags)] {
                b[s + o..s + o + 4].copy_from_slice(&v.to_le_bytes());
            }
        }
        // 字符串在数据节 0x800 起，表在数据节开头；两张表之间补一个零。
        let mut text = DATA + 0x800;
        let first = BASE + 0x2000;
        let second = first + u32::from(n1) * 4 + 4;
        for i in 0..u32::from(n1) + u32::from(n2) {
            let name = if i == 0 { "menu_result".to_owned() } else { format!("var{i}") };
            b[text..text + name.len()].copy_from_slice(name.as_bytes());
            let va = BASE + 0x2000 + (text - DATA) as u32;
            let slot = if i < u32::from(n1) { first + i * 4 } else { second + (i - u32::from(n1)) * 4 };
            let at = DATA + (slot - BASE - 0x2000) as usize;
            b[at..at + 4].copy_from_slice(&va.to_le_bytes());
            text += name.len() + 1;
        }
        let mut code = vec![0x90u8; 0x40];
        for (base, n) in [(first, n1), (second, n2)] {
            if stack {
                // mov [ebp-8], n; … cmp ecx, [ebp-8]; jge
                code.extend([0xC7, 0x45, 0xF8, n, 0, 0, 0, 0x90, 0x90, 0x8B, 0x4D, 0xF4, 0x3B, 0x4D, 0xF8, 0x7D, 0x2C, 0x8B, 0x45, 0xF4]);
            }
            code.extend([0x8B, 0x04, 0xB5]);
            code.extend(base.to_le_bytes());
            code.extend([0x50, 0x90, 0x90]);
            if !stack {
                code.extend([0x46, 0x83, 0xFE, n, 0x7C, 0xD3]);
            }
        }
        code.extend([0x90, 0x8D, 0x46, returned, 0xC3]);
        b[CODE..CODE + code.len()].copy_from_slice(&code);
        b
    }

    /// 两种编译写法都读得出两张表：名字按编号排好，系统变量个数对。
    #[test]
    fn both_code_forms() {
        for stack in [false, true] {
            let v = Variables::from_exe(&exe(25, 20, stack, 25)).unwrap();
            assert_eq!((v.names.len(), v.system), (45, 25), "{stack}");
            assert_eq!(v.names[0], "menu_result");
            assert_eq!(v.names[25], "var25");
            assert_eq!(v.lookup("var44"), Some(44));
        }
    }

    /// 函数不匹配（返回时加的不是系统变量个数）、没有函数、不是 PE：报错，不去认“像指针数组的东西”。
    #[test]
    fn no_function_is_an_error() {
        assert!(Variables::from_exe(&exe(25, 20, false, 24)).is_err());
        let mut b = exe(25, 20, false, 25);
        b[CODE..CODE + 0x200].fill(0x90);
        assert!(Variables::from_exe(&b).is_err());
        assert!(Variables::from_exe(b"MZ").is_err());
    }

    /// 没有主程序是空表；两个主程序不一致报错。
    #[test]
    fn programs_in_a_folder() {
        let dir = std::env::temp_dir().join(format!("vnab-params-exe-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("setup.exe"), b"MZ").unwrap();
        assert!(Variables::from_game(&dir).unwrap().names.is_empty());
        assert!(finfo_layout(&dir).unwrap().is_none());
        let mark = |mut b: Vec<u8>, extra: &[u8]| {
            b.extend(b"[SCR-PARAMS]\0[SCR-MESSAGE]\0");
            b.extend(extra);
            b
        };
        let tree = b".?AV?$x@VfileinfoFolder@CArchiverInfo@File@@@";
        std::fs::write(dir.join("Game.exe"), mark(exe(25, 20, false, 25), tree)).unwrap();
        assert_eq!(Variables::from_game(&dir).unwrap().names.len(), 45);
        assert_eq!(finfo_layout(&dir).unwrap(), Some(FinfoLayout::Tree));
        std::fs::write(dir.join("Game_chs.exe"), mark(exe(25, 21, false, 25), b".?AV?$x@V_list@CArchiverInfo@File@@@")).unwrap();
        assert!(Variables::from_game(&dir).is_err());
        assert!(finfo_layout(&dir).is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// 样本：每部的主程序都定位得到查找函数，布局也认得出。
    #[test]
    #[ignore = "需要样本游戏目录（VNAB_PARAMS_SAMPLES）"]
    fn samples_programs() {
        for g in crate::samples::games() {
            let v = Variables::from_game(&g).unwrap_or_else(|e| panic!("{}: {e:#}", g.display()));
            let layout = finfo_layout(&g).unwrap_or_else(|e| panic!("{}: {e:#}", g.display()));
            assert_eq!(v.lookup("menu_result"), Some(0), "{}", g.display());
            assert!(v.lookup("prog_param00").is_some_and(|i| usize::from(i) < v.system), "{}", g.display());
            eprintln!("{:<4} 系统变量 {}，共 {}；finfo {layout:?}", crate::samples::short(&g), v.system, v.names.len());
        }
    }
}
