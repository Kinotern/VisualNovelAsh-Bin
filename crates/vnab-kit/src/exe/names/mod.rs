//! 从程序里静态读出“被代码当文件名用的字符串”：字符串常量被代码引用，值（指针、拷进缓冲、拼起来、装进对象）
//! 一路流到打开 / 读取文件的函数的名字参数，就是程序按名字去读的文件。只看文件，不运行、不加载。
//!
//! - 读取函数：导入的 Win32 / C 运行库函数（[`imports`]：`CreateFile`、`fopen`、`GetPrivateProfileString` …，
//!   新建 / 写的不算），加上引擎认出来的自己的读取函数（[`Reader`]，按引擎的特征定位，不写死地址）。
//! - 每个函数算一份摘要（被调函数先算）：哪些输入（寄存器、栈参数、它们指向的对象里的字段）会流到读取函数、
//!   往输入所指的对象里写了什么名字、返回什么；调用处按摘要把实参代进去。所以经过包装函数、对象构造的也找得到。
//! - 字符串拼接：`strcpy` / `strcat` / `sprintf` 一类导入按语义算；编译器展开的复制、找结尾循环和 `rep movs`、
//!   `repne scas` 按指令算；常量按 4 / 8 / 16 字节搬进缓冲的也认。拼不全的（运行时的目录、`%d`）是“部分名字”，
//!   算不出的段写明是什么。
//! - 全局变量：写进全局变量的名字、在别的函数里读出来用的，最后对一遍。
//!
//! 引擎用 [`analyze`] 得到 [`Found`]；写依据用 [`Found::detail`]。压缩 / 加壳的程序读不出，[`packed`] 给出依据。

mod exec;
pub mod imports;
mod value;

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path as FsPath;
use std::sync::{Mutex, PoisonError};

use anyhow::Result;
use rayon::prelude::*;
use vnab_core::encoding::Codepage;

pub use value::{Hole, Loc, Name, Part, Path, Root};

use super::image::Image;
use imports::Imp;

/// 引擎自己的一个读取函数：`func` 的输入 `input` 是名字（`w`：1 是单字节字符串，2 是 UTF-16）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reader {
    pub func: u32,
    pub input: Loc,
    pub w: u8,
    /// 悬停说明里怎么称呼它（如“XP3 存储的读取函数”）。
    pub label: String,
}

/// 分析的设置。
#[derive(Debug, Clone, Default)]
pub struct Options {
    pub readers: Vec<Reader>,
    /// 推断对象构造：调用把名字和一个还没有名字的栈上 / 新对象指针（第一个输入）一起传给函数时，对象带上名字
    /// （C++ 字符串类的构造、赋值；见 [`exec`] 的 `infer`）。
    pub infer: bool,
    /// 要记下的调用：参数里有这些字符串常量（找引擎的注册表用）。
    pub watch: Vec<String>,
    /// 要记下的调用：调这些函数的（全部注册调用）。
    pub watch_callees: Vec<u32>,
    /// 待查输入：(函数, 值)；记下这个值（和由它构造出的对象）交给了哪些函数（[`Analysis::consumers`]）。
    pub markers: Vec<(u32, Path)>,
    /// 单字节字符串的编码（默认 cp932）。
    pub ansi: Option<Codepage>,
}

/// 摘要里的一个“流到读取函数”：这个名字（含输入的路径）交给了读取函数。
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct SinkUse {
    pub name: Name,
    pub w: u8,
    /// 从这个函数里的调用处起，一路到读取函数的调用处。
    pub sites: Vec<u32>,
    pub reader: usize,
}

/// 写到某处的东西：字符串（内容），或一个值（指针）。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) enum W {
    Content(Name),
    Val(Path),
}

/// 一个函数的摘要。
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct Summary {
    pub pops: Option<u16>,
    /// 当输入读的寄存器（位）。
    pub reg_in: u8,
    /// 读到的栈参数的末尾（`[esp+args]` 之前）。
    pub args: i32,
    pub sinks: Vec<SinkUse>,
    pub writes: Vec<(Path, W)>,
    pub ret: Option<W>,
    pub chkstk: bool,
    /// 不返回（抛异常、退出进程）。
    pub noreturn: bool,
}

/// 一个函数里流到读取函数、和输入无关的名字。
#[derive(Debug, Clone)]
pub(crate) struct Use {
    pub name: Name,
    pub w: u8,
    pub sites: Vec<u32>,
    pub reader: usize,
    pub func: u32,
}

/// 记下的一次调用（[`Options::watch`]）。
#[derive(Debug, Clone)]
pub struct CallRec {
    pub func: u32,
    pub site: u32,
    /// 直接调用的目标。
    pub callee: Option<u32>,
    pub args: Vec<ArgRec>,
}

/// 调用的一个参数：位置、是字符串常量的话是什么、里面的函数指针（直接的，或这个值由哪次调用造出、那次调用的参数里的）。
#[derive(Debug, Clone)]
pub struct ArgRec {
    pub input: Loc,
    pub text: Option<String>,
    pub code: Vec<u32>,
}

/// 待查输入交给了谁：在 `func` 的 `site` 处交给 `callee` 的 `input`；`level` 是经过几层构造（0 是原样）。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Consumer {
    pub func: u32,
    pub site: u32,
    pub callee: u32,
    pub input: Loc,
    pub level: u8,
}

pub(crate) struct Ctx<'a> {
    pub img: &'a Image,
    pub imps: HashMap<u32, (Option<Imp>, usize)>,
    thunks: HashMap<u32, u32>,
    pub readers: HashMap<u32, Vec<(Loc, u8, usize)>>,
    pub sums: HashMap<u32, Summary>,
    written: HashSet<u32>,
    starts: HashSet<u32>,
    pub infer: bool,
    pub watch: HashSet<String>,
    pub watch_callees: HashSet<u32>,
    ansi: Codepage,
    texts: Mutex<HashMap<(u32, u8), Option<String>>>,
    literals: Mutex<HashMap<u32, bool>>,
}

/// 供 [`exec::Run`] 各工作线程独享的零锁解码缓存。
#[derive(Default)]
pub(crate) struct LocalCache {
    extra: RefCell<HashMap<u32, Option<iced_x86::Instruction>>>,
    texts: RefCell<HashMap<(u32, u8), Option<String>>>,
    literals: RefCell<HashMap<u32, bool>>,
}

impl LocalCache {
    pub fn fetch(&self, cx: &Ctx<'_>, ip: u32) -> Option<iced_x86::Instruction> {
        if let Some(k) = cx.img.index(ip) {
            return Some(cx.img.ins[k]);
        }
        if let Some(&i) = self.extra.borrow().get(&ip) {
            return i;
        }
        let i = cx.decode_extra(ip);
        self.extra.borrow_mut().insert(ip, i);
        i
    }

    pub fn literal(&self, cx: &Ctx<'_>, va: u32) -> bool {
        if let Some(&hit) = self.literals.borrow().get(&va) {
            return hit;
        }
        let hit = self.has_text(cx, va, 1) || self.has_text(cx, va, 2);
        self.literals.borrow_mut().insert(va, hit);
        hit
    }

    fn has_text(&self, cx: &Ctx<'_>, va: u32, w: u8) -> bool {
        if let Some(hit) = self.texts.borrow().get(&(va, w)) {
            return hit.is_some();
        }
        let res = cx.decode_text(va, w);
        let ok = res.is_some();
        self.texts.borrow_mut().insert((va, w), res);
        ok
    }

    pub fn text(&self, cx: &Ctx<'_>, va: u32, w: u8) -> Option<String> {
        if let Some(hit) = self.texts.borrow().get(&(va, w)) {
            return hit.clone();
        }
        let res = cx.decode_text(va, w);
        self.texts.borrow_mut().insert((va, w), res.clone());
        res
    }
}

impl Ctx<'_> {
    pub(crate) fn decode_extra(&self, ip: u32) -> Option<iced_x86::Instruction> {
        self.img.file_at(ip).filter(|_| self.img.is_code(ip)).and_then(|b| {
            let mut d = iced_x86::Decoder::with_ip(32, &b[..b.len().min(16)], u64::from(ip), iced_x86::DecoderOptions::NONE);
            let i = d.decode();
            (!i.is_invalid()).then_some(i)
        })
    }

    pub fn is_start(&self, va: u32) -> bool {
        self.starts.contains(&va)
    }

    pub fn thunk(&self, f: u32) -> Option<u32> {
        self.thunks.get(&f).copied()
    }

    /// 代码里有直接写这个地址的指令。
    pub fn written(&self, va: u32) -> bool {
        self.written.contains(&(va & !3))
    }

    pub fn file_int(&self, va: u32, n: u8) -> Option<u32> {
        let b = self.img.file_at(va)?;
        let n = usize::from(n.min(4));
        let b = b.get(..n)?;
        Some(b.iter().rev().fold(0u32, |a, &x| (a << 8) | u32::from(x)))
    }

    /// `va` 处有字符串常量（单字节或 UTF-16），带缓存。
    pub fn literal(&self, va: u32) -> bool {
        if let Some(&hit) = self.literals.lock().unwrap_or_else(PoisonError::into_inner).get(&va) {
            return hit;
        }
        let hit = self.has_text(va, 1) || self.has_text(va, 2);
        self.literals.lock().unwrap_or_else(PoisonError::into_inner).insert(va, hit);
        hit
    }

    fn has_text(&self, va: u32, w: u8) -> bool {
        let cached = self.texts.lock().unwrap_or_else(PoisonError::into_inner).get(&(va, w)).map(Option::is_some);
        if let Some(ok) = cached {
            return ok;
        }
        let res = self.decode_text(va, w);
        let ok = res.is_some();
        self.texts.lock().unwrap_or_else(PoisonError::into_inner).insert((va, w), res);
        ok
    }

    /// `va` 处 `w` 宽的字符串（可打印、NUL 结尾、1–260 个字符），带缓存。
    pub fn text(&self, va: u32, w: u8) -> Option<String> {
        let cached = self.texts.lock().unwrap_or_else(PoisonError::into_inner).get(&(va, w)).cloned();
        if let Some(hit) = cached {
            return hit;
        }
        let res = self.decode_text(va, w);
        self.texts.lock().unwrap_or_else(PoisonError::into_inner).insert((va, w), res.clone());
        res
    }

    pub(crate) fn decode_text(&self, va: u32, w: u8) -> Option<String> {
        let b = self.img.file_at(va)?;
        if w == 2 {
            let mut units = Vec::new();
            for c in b.as_chunks::<2>().0.iter().take(261) {
                let u = u16::from_le_bytes(*c);
                if u == 0 {
                    break;
                }
                if u < 0x20 {
                    return None;
                }
                units.push(u);
            }
            if units.is_empty() || units.len() > 260 || b.len() < units.len() * 2 + 2 {
                return None;
            }
            // 大多数字的两个字节都是可打印 ASCII：是单字节字符串按两个字节读错了（`kr` 读成“牫”）。
            let ascii = |x: u16| (x & 0xFF == 0 || (0x20..0x7F).contains(&(x & 0xFF))) && (0x20..0x7F).contains(&(x >> 8));
            if units.iter().filter(|&&u| ascii(u)).count() * 3 >= units.len() * 2 {
                return None;
            }
            String::from_utf16(&units).ok()
        } else {
            let end = b.iter().take(261).position(|&c| c == 0)?;
            let s = &b[..end];
            if s.is_empty() || s.iter().any(|&c| c < 0x20 || c == 0x7F) {
                return None;
            }
            if s.is_ascii() {
                return Some(String::from_utf8_lossy(s).into_owned());
            }
            vnab_core::encoding::clean(s, self.ansi).then(|| vnab_core::encoding::decode(s, self.ansi))
        }
    }
}

/// 读出的一个文件名。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Found {
    /// 名字；部分名字里算不出的段写成 `…`，各段先后算不出的用 ` + ` 连。
    pub name: String,
    /// 整个名字都算出来了。
    pub complete: bool,
    /// 部分名字最后一段已知的路径（算不出的段之后、从分隔符起），如 `…\yscfg.dat` 的 `yscfg.dat`。
    pub tail: Option<String>,
    /// 用到的字符串常量：(文件偏移, 地址, 写法)。
    pub strings: Vec<(usize, u32, &'static str)>,
    /// 名字交给读取函数（或交给会把它交给读取函数的函数）的调用处，和所在函数。
    pub site: u32,
    pub func: u32,
    /// 调用链上各层的调用处（第一个是 `site`，最后一个直接调读取函数）。
    pub chain: Vec<u32>,
    /// 读取函数。
    pub reader: String,
    /// 算不出的段各是什么。
    pub holes: Vec<String>,
    /// 推断出的、把名字装进对象的函数。
    pub built: Vec<u32>,
}

impl Found {
    /// 悬停说明：哪个程序、字符串在哪、在哪里交给了哪个读取函数。`at` 是映像在文件里的起点（附在别的程序后面时）。
    #[must_use]
    pub fn detail(&self, exe: &FsPath, at: usize) -> String {
        let file = exe.file_name().map_or_else(|| exe.display().to_string(), |n| n.to_string_lossy().into_owned());
        let zh = vnab_core::i18n::zh();
        let strings: Vec<String> = self
            .strings
            .iter()
            .map(|&(o, va, form)| {
                if zh {
                    format!("偏移 0x{:X}（地址 0x{va:X}）的 {form} 字符串", o + at)
                } else {
                    format!("{form} string at offset 0x{:X} (address 0x{va:X})", o + at)
                }
            })
            .collect();
        let chain: Vec<String> = self.chain.iter().map(|c| format!("0x{c:X}")).collect();
        let mut s = if zh {
            format!("{file}：{}；在函数 0x{:X} 的 {} 处交给 {}", strings.join("、"), self.func, chain.join(" → "), self.reader)
        } else {
            format!("{file}: {}; passed at {} in function 0x{:X} to {}", strings.join(", "), chain.join(" → "), self.func, self.reader)
        };
        if !self.built.is_empty() {
            let b: Vec<String> = self.built.iter().map(|c| format!("0x{c:X}")).collect();
            s += &if zh { format!("；经 {} 装进字符串对象", b.join("、")) } else { format!("; put into a string object by {}", b.join(", ")) };
        }
        if !self.holes.is_empty() {
            s += &if zh { format!("；无法求值的部分：{}", self.holes.join("、")) } else { format!("; not computable: {}", self.holes.join(", ")) };
        }
        s
    }
}

/// 分析结果。
#[derive(Debug, Clone, Default)]
pub struct Analysis {
    pub found: Vec<Found>,
    pub watched: Vec<CallRec>,
    pub consumers: Vec<Consumer>,
    /// 执行超出上限、没走完的函数个数。
    pub incomplete: usize,
}

fn written_globals_slice(ins: &[iced_x86::Instruction]) -> HashSet<u32> {
    let mut out = HashSet::new();
    let mut f = iced_x86::InstructionInfoFactory::new();
    for i in ins {
        let has_abs = (0..i.op_count()).any(|n| i.op_kind(n) == iced_x86::OpKind::Memory)
            && i.memory_base() == iced_x86::Register::None
            && i.memory_index() == iced_x86::Register::None;
        if !has_abs {
            continue;
        }
        let info = f.info(i);
        for m in info.used_memory() {
            if matches!(
                m.access(),
                iced_x86::OpAccess::Write | iced_x86::OpAccess::ReadWrite | iced_x86::OpAccess::CondWrite | iced_x86::OpAccess::ReadCondWrite
            ) && m.base() == iced_x86::Register::None
            {
                let a = u64::from(m.displacement() as u32);
                let size = u64::from(m.memory_size().size().max(1) as u32);
                let mut x = a & !3;
                let end = a.saturating_add(size).min(u64::from(u32::MAX) + 1);
                while x < end {
                    out.insert(x as u32);
                    x += 4;
                }
            }
        }
    }
    out
}

fn written_globals(img: &Image) -> HashSet<u32> {
    if img.ins.len() < 65_536 {
        return written_globals_slice(&img.ins);
    }
    img.ins.par_chunks(16_384).map(written_globals_slice).reduce(HashSet::new, |mut acc, part| {
        acc.extend(part);
        acc
    })
}

/// 调用图的强连通分量按 DAG 层级分组（被调层在前，同层各 SCC 互不依赖、可安全并行）。
fn order_levels(img: &Image, starts: &[u32]) -> Vec<Vec<Vec<u32>>> {
    let n = starts.len();
    if n == 0 {
        return Vec::new();
    }
    let ix: HashMap<u32, usize> = starts.iter().enumerate().map(|(k, &s)| (s, k)).collect();
    let mut edges: Vec<Vec<usize>> = vec![Vec::new(); n];
    for (k, &s) in starts.iter().enumerate() {
        let Some(range) = img.function(s) else { continue };
        for i in &img.ins[range] {
            if matches!(i.flow_control(), iced_x86::FlowControl::Call | iced_x86::FlowControl::UnconditionalBranch)
                && i.op0_kind() == iced_x86::OpKind::NearBranch32
                && let Some(&t) = ix.get(&i.near_branch32())
                && t != k
            {
                edges[k].push(t);
            }
        }
    }
    // Tarjan（迭代）：输出的 SCC 满足被调 SCC 编号严格小于调用者 SCC 编号。
    let (mut index, mut low, mut on) = (vec![usize::MAX; n], vec![0usize; n], vec![false; n]);
    let (mut stack, mut scc_indices, mut next) = (Vec::new(), Vec::new(), 0usize);
    for root in 0..n {
        if index[root] != usize::MAX {
            continue;
        }
        let mut call: Vec<(usize, usize)> = vec![(root, 0)];
        while let Some(&mut (v, ref mut ei)) = call.last_mut() {
            if *ei == 0 && index[v] == usize::MAX {
                index[v] = next;
                low[v] = next;
                next += 1;
                stack.push(v);
                on[v] = true;
            }
            if let Some(&w) = edges[v].get(*ei) {
                *ei += 1;
                if index[w] == usize::MAX {
                    call.push((w, 0));
                } else if on[w] {
                    low[v] = low[v].min(index[w]);
                }
                continue;
            }
            call.pop();
            if let Some(&(p, _)) = call.last() {
                low[p] = low[p].min(low[v]);
            }
            if low[v] == index[v] {
                let mut scc = Vec::new();
                while let Some(w) = stack.pop() {
                    on[w] = false;
                    scc.push(w);
                    if w == v {
                        break;
                    }
                }
                scc_indices.push(scc);
            }
        }
    }
    let mut scc_of = vec![0usize; n];
    for (sid, nodes) in scc_indices.iter().enumerate() {
        for &u in nodes {
            scc_of[u] = sid;
        }
    }
    let mut scc_level = vec![0usize; scc_indices.len()];
    let mut max_level = 0usize;
    for (sid, nodes) in scc_indices.iter().enumerate() {
        let mut lvl = 0usize;
        for &u in nodes {
            for &v in &edges[u] {
                let target_sid = scc_of[v];
                if target_sid != sid {
                    lvl = lvl.max(scc_level[target_sid] + 1);
                }
            }
        }
        scc_level[sid] = lvl;
        max_level = max_level.max(lvl);
    }
    let mut by_level: Vec<Vec<Vec<u32>>> = vec![Vec::new(); max_level + 1];
    for (sid, nodes) in scc_indices.into_iter().enumerate() {
        by_level[scc_level[sid]].push(nodes.into_iter().map(|w| starts[w]).collect());
    }
    by_level
}

fn context<'a>(img: &'a Image, opts: &Options) -> (Ctx<'a>, Vec<String>) {
    let mut labels: Vec<String> = Vec::new();
    let mut label = |s: String| -> usize {
        match labels.iter().position(|x| *x == s) {
            Some(k) => k,
            None => {
                labels.push(s);
                labels.len() - 1
            }
        }
    };
    let mut imps = HashMap::new();
    let mut thunks = HashMap::new();
    let starts: HashSet<u32> = img.starts().iter().copied().collect();
    for i in &img.ins {
        if i.mnemonic() == iced_x86::Mnemonic::Jmp
            && i.op0_kind() == iced_x86::OpKind::Memory
            && i.memory_base() == iced_x86::Register::None
            && i.memory_index() == iced_x86::Register::None
        {
            let slot = i.memory_displacement32();
            if img.import(slot).is_some() {
                thunks.insert(i.ip32(), slot);
            }
        }
    }
    let mut slots: Vec<u32> = Vec::new();
    for i in &img.ins {
        for v in super::image::operands(i) {
            if img.import(v).is_some() {
                slots.push(v);
            }
        }
    }
    slots.sort_unstable();
    slots.dedup();
    for slot in slots {
        if let Some((dll, func)) = img.import(slot) {
            let imp = imports::of(func);
            let l = label(format!("{dll}!{func}"));
            imps.insert(slot, (imp, l));
        }
    }
    let mut readers: HashMap<u32, Vec<(Loc, u8, usize)>> = HashMap::new();
    for r in &opts.readers {
        let l = label(r.label.clone());
        readers.entry(r.func).or_default().push((r.input, r.w, l));
    }
    let cx = Ctx {
        img,
        imps,
        thunks,
        readers,
        sums: HashMap::new(),
        written: written_globals(img),
        starts,
        infer: opts.infer,
        watch: opts.watch.iter().cloned().collect(),
        watch_callees: opts.watch_callees.iter().copied().collect(),
        ansi: opts.ansi.unwrap_or(Codepage::Cp932),
        texts: Mutex::default(),
        literals: Mutex::default(),
    };
    (cx, labels)
}

/// 分析整个程序。
pub fn analyze(img: &Image, opts: &Options) -> Result<Analysis> {
    let (mut cx, labels) = context(img, opts);
    let mut markers: HashMap<u32, Vec<Path>> = HashMap::new();
    for (f, p) in &opts.markers {
        markers.entry(*f).or_default().push(p.clone());
    }
    // 待查输入所在的函数不一定是哪里直接调用的（原生方法只经函数指针用）：也执行。
    let mut starts: Vec<u32> = img.starts().to_vec();
    starts.extend(opts.markers.iter().map(|m| m.0));
    starts.extend(pointed(img));
    starts.sort_unstable();
    starts.dedup();
    let mut results: BTreeMap<u32, exec::Out> = BTreeMap::new();
    let seq_cache = LocalCache::default();
    let run_seq = |cx: &mut Ctx<'_>, cache: &LocalCache, f: u32, results: &mut BTreeMap<u32, exec::Out>| -> bool {
        let out = exec::Run::new(cx, cache, f, markers.get(&f).cloned().unwrap_or_default()).exec();
        let changed = cx.sums.get(&f) != Some(&out.sum);
        cx.sums.insert(f, out.sum.clone());
        results.insert(f, out);
        changed
    };
    for level in order_levels(img, &starts) {
        let mut singles: Vec<u32> = Vec::new();
        let mut multis: Vec<Vec<u32>> = Vec::new();
        for scc in level {
            if scc.len() == 1 {
                singles.push(scc[0]);
            } else {
                multis.push(scc);
            }
        }
        if singles.len() >= 16 {
            let batch: Vec<(u32, exec::Out)> = singles
                .par_iter()
                .map_init(LocalCache::default, |cache, &f| {
                    let out = exec::Run::new(&cx, cache, f, markers.get(&f).cloned().unwrap_or_default()).exec();
                    (f, out)
                })
                .collect();
            for (f, out) in batch {
                cx.sums.insert(f, out.sum.clone());
                results.insert(f, out);
            }
        } else {
            for f in singles {
                run_seq(&mut cx, &seq_cache, f, &mut results);
            }
        }
        for scc in multis {
            for &f in &scc {
                run_seq(&mut cx, &seq_cache, f, &mut results);
            }
            for &f in &scc {
                run_seq(&mut cx, &seq_cache, f, &mut results);
            }
        }
    }
    // 调用时还没有摘要的（间接调用、环里的）再算一遍（按地址有序遍历保证结果确定）。
    for _ in 0..2 {
        let again: Vec<u32> = results.iter().filter(|(_, o)| o.missing.iter().any(|m| cx.sums.contains_key(m))).map(|(&f, _)| f).collect();
        if again.is_empty() {
            break;
        }
        let mut changed = false;
        if again.len() >= 16 {
            let batch: Vec<(u32, exec::Out)> = again
                .par_iter()
                .map_init(LocalCache::default, |cache, &f| {
                    let out = exec::Run::new(&cx, cache, f, markers.get(&f).cloned().unwrap_or_default()).exec();
                    (f, out)
                })
                .collect();
            for (f, out) in batch {
                changed |= cx.sums.get(&f) != Some(&out.sum);
                cx.sums.insert(f, out.sum.clone());
                results.insert(f, out);
            }
        } else {
            for f in again {
                changed |= run_seq(&mut cx, &seq_cache, f, &mut results);
            }
        }
        if !changed {
            break;
        }
    }
    Ok(collect(&cx, &labels, results))
}

/// 只经指针用的函数（全局对象的初始化函数表、回调）：数据节里指向代码的值，落在一条指令的开头、前面是填充（`int3`、`nop`）
/// 或返回 / 跳转。直接调用的目标已经在函数起点里。
fn pointed(img: &Image) -> Vec<u32> {
    let mut out: Vec<u32> = img
        .data_pointers_to_code()
        .into_iter()
        .filter(|&v| {
            let Some(k) = img.index(v) else { return false };
            k == 0 || {
                let p = &img.ins[k - 1];
                matches!(
                    p.mnemonic(),
                    iced_x86::Mnemonic::Int3 | iced_x86::Mnemonic::Nop | iced_x86::Mnemonic::Ret | iced_x86::Mnemonic::Retf | iced_x86::Mnemonic::Jmp
                )
            }
        })
        .collect();
    out.sort_unstable();
    out.dedup();
    out
}

/// 只执行给定的函数（不算摘要，所有调用都当没有摘要）：找注册表、待查输入用。
#[must_use]
pub fn analyze_only(img: &Image, funcs: &[u32], opts: &Options) -> Analysis {
    let (cx, labels) = context(img, opts);
    let mut markers: HashMap<u32, Vec<Path>> = HashMap::new();
    for (f, p) in &opts.markers {
        markers.entry(*f).or_default().push(p.clone());
    }
    let results: BTreeMap<u32, exec::Out> = if funcs.len() >= 16 {
        funcs
            .par_iter()
            .map_init(LocalCache::default, |cache, &f| {
                let out = exec::Run::new(&cx, cache, f, markers.get(&f).cloned().unwrap_or_default()).exec();
                (f, out)
            })
            .collect()
    } else {
        let cache = LocalCache::default();
        funcs.iter().map(|&f| (f, exec::Run::new(&cx, &cache, f, markers.get(&f).cloned().unwrap_or_default()).exec())).collect()
    };
    collect(&cx, &labels, results)
}

/// 引用了这些字节串（字符串常量，含结尾的 NUL）的函数起点。
#[must_use]
pub fn functions_using(img: &Image, needles: &[Vec<u8>]) -> Vec<u32> {
    let mut vas = HashSet::new();
    let bytes = img.bytes();
    for n in needles {
        if n.is_empty() {
            continue;
        }
        let mut at = 0;
        while let Some(p) = bytes.get(at..).and_then(|b| vnab_core::search::find_bytes_first(b, n, false)) {
            if let Some(va) = img.va_of(at + p) {
                vas.insert(va);
            }
            at += p + 1;
        }
    }
    let mut out: Vec<u32> = img
        .ins
        .iter()
        .filter(|i| super::image::operands(i).iter().any(|v| vas.contains(v)))
        .filter_map(|i| img.function(i.ip32()).map(|r| img.ins[r.start].ip32()))
        .collect();
    out.sort_unstable();
    out.dedup();
    out
}

/// 全局变量里写着的东西：目标路径 → 写的各样。
struct Globals(HashMap<Path, Vec<W>>);

impl Globals {
    /// `p` 的值当名字用时的各种可能（同 `exec::name_of`：所指的内容，或所指处存的指针所指的内容）。
    fn names(&self, cx: &Ctx<'_>, p: &Path, depth: u8) -> Vec<Name> {
        let mut out = Vec::new();
        if depth > 3 {
            return out;
        }
        let content = |t: &Path, out: &mut Vec<Name>| {
            for w in self.0.get(t).into_iter().flatten() {
                if let W::Content(n) = w {
                    out.extend(self.expand(cx, n, depth + 1));
                }
            }
        };
        content(p, &mut out);
        if p.steps.is_empty()
            && let Root::Glob(a) = p.root
        {
            let a = a.wrapping_add(p.off as u32);
            if cx.literal(a) && !cx.written(a) {
                out.push(Name::one(Part::Mem(a)));
            }
        }
        content(&p.load(0), &mut out);
        for w in self.0.get(p).into_iter().flatten() {
            if let W::Val(q) = w {
                if q.steps.is_empty()
                    && let Root::Glob(a) = q.root
                    && cx.literal(a.wrapping_add(q.off as u32))
                {
                    out.push(Name::one(Part::Mem(a.wrapping_add(q.off as u32))));
                } else {
                    content(q, &mut out);
                }
            }
        }
        out.dedup();
        out.truncate(8);
        out
    }

    /// 名字里 `Of(全局)` 的段换成写进去的东西（几种可能就几个名字）；不匹配的成“运行时写入的全局缓冲”。
    fn expand(&self, cx: &Ctx<'_>, n: &Name, depth: u8) -> Vec<Name> {
        let mut acc = vec![Name { parts: Vec::new(), loose: n.loose, built: n.built.clone() }];
        for part in &n.parts {
            match part {
                Part::Of(p) if !p.is_input() => {
                    let alts = self.names(cx, p, depth);
                    if alts.is_empty() {
                        let a = match p.root {
                            Root::Glob(a) => a,
                            Root::In(_) => 0,
                        };
                        for x in &mut acc {
                            x.parts.push(Part::Hole(Hole::Global(a)));
                        }
                    } else {
                        let mut next = Vec::new();
                        for x in &acc {
                            for alt in &alts {
                                next.push(x.clone().then(alt));
                            }
                        }
                        next.truncate(8);
                        acc = next;
                    }
                }
                _ => {
                    for x in &mut acc {
                        x.parts.push(part.clone());
                    }
                }
            }
        }
        acc
    }
}

fn hole_text(h: &Hole) -> String {
    match h {
        Hole::Global(a) => vnab_core::trf!("全局缓冲 0x{a:X} 的内容（运行时写入）", "the content of the global buffer 0x{a:X} (written at run time)"),
        Hole::Module => vnab_core::tr!("程序自己的路径（GetModuleFileName）", "the program's own path (GetModuleFileName)").to_owned(),
        Hole::CurDir => vnab_core::tr!("当前目录（GetCurrentDirectory）", "the current directory (GetCurrentDirectory)").to_owned(),
        Hole::Format(s) => vnab_core::trf!("格式转换 {s}", "the conversion {s}"),
        Hole::Arg => vnab_core::tr!("一起传进构造函数的、值无法求值的参数", "an argument passed with it to the constructor whose value is unknown").to_owned(),
        Hole::Marker(_) | Hole::Unknown => vnab_core::tr!("无法求值的值", "an unknown value").to_owned(),
    }
}

/// 名字解成文字。字符串常量解不出（不是这个宽度的字符串）的整个不算。
/// 解出的名字：文字、完整不完整、最后已知的一段、用到的字符串常量、算不出的段。
type Rendered = (String, bool, Option<String>, Vec<(usize, u32, &'static str)>, Vec<String>);

fn render(cx: &Ctx<'_>, n: &Name, w: u8) -> Option<Rendered> {
    let form = if w == 2 { "UTF-16LE" } else { "ASCII" };
    let mut pieces: Vec<Option<String>> = Vec::new();
    // 每段是不是“目录那样的空缺”。
    let mut dir_hole: Vec<bool> = Vec::new();
    let (mut strings, mut holes) = (Vec::new(), Vec::new());
    let mut prev: Option<&Part> = None;
    for p in &n.parts {
        // 同一段接连出现（循环里接了几次）只算一次。
        if prev == Some(p) && !matches!(p, Part::Hole(_)) {
            continue;
        }
        prev = Some(p);
        match p {
            Part::Mem(va) => {
                let t = cx.text(*va, w)?;
                strings.push((cx.img.offset(*va)?, *va, form));
                pieces.push(Some(t));
            }
            Part::Text(t) => pieces.push(Some(t.clone())),
            Part::Hole(h) => {
                holes.push(hole_text(h));
                pieces.push(None);
                dir_hole.resize(pieces.len() - 1, false);
                dir_hole.push(matches!(h, Hole::CurDir | Hole::Module | Hole::Global(_)));
            }
            Part::Of(p) => {
                dir_hole.resize(pieces.len(), false);
                dir_hole.push(true);
                holes.push(hole_text(&Hole::Global(match p.root {
                    Root::Glob(a) => a,
                    Root::In(_) => 0,
                })));
                pieces.push(None);
            }
        }
    }
    if strings.is_empty() && !pieces.iter().any(|p| p.as_ref().is_some_and(|t| !t.is_empty())) {
        return None;
    }
    let complete = !n.loose && pieces.iter().all(Option::is_some);
    let text = if n.loose {
        pieces.iter().map(|p| p.clone().unwrap_or_else(|| "?".into())).collect::<Vec<_>>().join(" + ")
    } else {
        let mut s = String::new();
        for p in &pieces {
            match p {
                Some(t) => s += t,
                None if !s.ends_with('…') => s.push('…'),
                None => {}
            }
        }
        collapse_separators(&s)
    };
    // 只有扩展名（`.sli`）的不是文件名：是拼在别的名字后面的那段，拼法没算出来。
    let ext_only = text.starts_with('.') && !text[1..].contains(['.', '\\', '/']);
    // 空缺三段以上的（层层推断拼出来的）说不清是哪个文件，不列。
    let gaps = pieces.iter().filter(|p| p.is_none()).count();
    if is_device(&text) || ext_only || !text.chars().any(char::is_alphanumeric) || (!complete && (!informative(&pieces) || gaps > 2)) {
        return None;
    }
    let tail = if complete || n.loose {
        None
    } else {
        let last_hole = pieces.iter().rposition(Option::is_none)?;
        let after: String = pieces[last_hole + 1..].iter().flatten().cloned().collect();
        match after.strip_prefix(['\\', '/']) {
            Some(t) => Some(t.to_owned()).filter(|t| !t.is_empty()),
            // 空缺是一个目录（当前目录、程序目录、运行时写的全局缓冲），后面直接是带扩展名的相对路径：也按它对。
            None if dir_hole.get(last_hole).copied().unwrap_or(false) && after.find('.').is_some_and(|k| k > 0) => Some(after),
            None => None,
        }
    };
    holes.dedup();
    Some((text, complete, tail, strings, holes))
}

/// 连着的几个路径分隔符算一个（拼接时多接了一个 `\`）。
fn collapse_separators(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        if matches!(c, '\\' | '/') && out.ends_with(c) {
            continue;
        }
        out.push(c);
    }
    out
}

/// Win32 的设备名（`CONOUT$` 之类）不是文件。
fn is_device(s: &str) -> bool {
    let u = s.to_ascii_uppercase();
    let stem = u.split('.').next().unwrap_or_default();
    matches!(stem, "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$")
        || ((stem.starts_with("COM") || stem.starts_with("LPT")) && stem.len() == 4 && stem.as_bytes()[3].is_ascii_digit())
}

/// 部分名字里已知的部分说得出是哪个文件：有一段至少三个字母数字，而且不只是扩展名（`….wav` 这种说不出是哪个）。
fn informative(pieces: &[Option<String>]) -> bool {
    let known: Vec<&String> = pieces.iter().flatten().filter(|t| !t.is_empty()).collect();
    let alnum = known.iter().any(|t| t.chars().filter(|c| c.is_alphanumeric()).count() >= 3);
    let only_ext = known.iter().all(|t| t.starts_with('.') && !t.contains(['\\', '/']));
    alnum && !only_ext
}

fn collect(cx: &Ctx<'_>, labels: &[String], results: BTreeMap<u32, exec::Out>) -> Analysis {
    let mut g: HashMap<Path, Vec<W>> = HashMap::new();
    let mut out = Analysis::default();
    let mut uses = Vec::new();
    for o in results.into_values() {
        for (t, w) in o.gwrites {
            let e = g.entry(t).or_default();
            if !e.contains(&w) && e.len() < 16 {
                e.push(w);
            }
        }
        uses.extend(o.uses);
        out.watched.extend(o.watched);
        out.consumers.extend(o.consumers);
        if !o.complete {
            out.incomplete += 1;
        }
    }
    let globals = Globals(g);
    let mut seen = HashSet::new();
    uses.sort_by_key(|u| (u.sites.first().copied().unwrap_or(0), u.func));
    for u in uses {
        for n in globals.expand(cx, &u.name, 0) {
            let Some((name, complete, tail, strings, holes)) = render(cx, &n, u.w) else { continue };
            let reader = labels.get(u.reader).cloned().unwrap_or_default();
            // “…\x”和“…x”是同一个（前面那段带不带分隔符）。
            let key = name.replace("…\\", "…").replace("…/", "…");
            if !seen.insert((key, reader.clone())) {
                continue;
            }
            let mut built = n.built.clone();
            built.dedup();
            out.found.push(Found { name, complete, tail, strings, site: u.sites[0], func: u.func, chain: u.sites.clone(), reader, holes, built });
        }
    }
    out.watched.sort_by_key(|c| c.site);
    out.consumers.sort_by_key(|c| (c.func, c.site));
    out.consumers.dedup();
    out
}

/// 程序被压缩 / 加壳、代码静态无法读取的确定性证据：可执行节在文件里为空（运行时才解压）。
#[must_use]
pub fn packed(img: &Image) -> Option<String> {
    packed_file(img.bytes())
}

/// 同 [`packed`]，通过 PE 节表检查确定性证据（非 PE 返回 `None`）。
#[must_use]
pub fn packed_file(bytes: &[u8]) -> Option<String> {
    use vnab_core::unpack::pe_util::{PeInfo, SCN_MEM_EXECUTE};
    let pe = PeInfo::parse(bytes).ok()?;
    let has_empty_exec = pe.sections.iter().any(|s| {
        if s.characteristics & SCN_MEM_EXECUTE == 0 {
            return false;
        }
        let start = s.raw_offset as usize;
        let end = start.saturating_add(s.raw_size as usize).min(bytes.len());
        let raw_len = end.saturating_sub(start.min(end));
        raw_len == 0 && s.virtual_size > 0
    });
    has_empty_exec.then(|| {
        vnab_core::tr!("可执行节在文件里是空的，代码运行时才解压出来", "an executable section is empty in the file; the code is unpacked at run time")
            .to_owned()
    })
}

#[cfg(test)]
mod tests;
