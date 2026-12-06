//! 32 位 PE 程序的静态视图：PE 节、导入表、全部指令（线性反汇编代码节）、函数边界、MSVC 的类型信息（RTTI）、字符串引用。
//!
//! 只读文件，不运行、不加载。函数起点 = 直接 `call` 的目标 ∪ RTTI 虚表里的每一项；一个函数从起点到下一个起点。
//! 代码节里会夹着跳转表等数据，所以从每个函数起点分段反汇编（见 [`Image::parse`]）。

use std::collections::{BTreeSet, HashMap};

use anyhow::{Context, Result, bail};
use iced_x86::{Decoder, DecoderOptions, Instruction, Mnemonic, OpKind};

/// 一个节：虚拟地址、虚拟大小、文件偏移、文件大小、是不是代码。
#[derive(Clone, Copy)]
struct Section {
    va: u32,
    vsize: u32,
    raw: u32,
    size: u32,
    code: bool,
    writable: bool,
}

pub struct Image {
    bytes: Vec<u8>,
    base: u32,
    sections: Vec<Section>,
    /// 代码节的全部指令，按地址排好。
    pub ins: Vec<Instruction>,
    /// 函数起点（排好、不重复）。
    starts: Vec<u32>,
    /// 虚表地址 → RTTI 类型名（`.?AV…@@` 去掉 `.?AV` 和末尾 `@@`，如 `CTitleBtn@TitleScene`）。
    vtables: HashMap<u32, String>,
    /// 导入表：IAT 里一项的地址 → (DLL 名, 函数名；按序号导入的是 `#序号`)。
    imports: HashMap<u32, (String, String)>,
}

impl Image {
    pub fn parse(bytes: Vec<u8>) -> Result<Self> {
        let (base, sections) = headers(&bytes).context(vnab_core::tr!("不是 32 位 PE 程序", "not a 32-bit PE program"))?;
        let mut img = Image { bytes, base, sections, ins: Vec::new(), starts: Vec::new(), vtables: HashMap::new(), imports: HashMap::new() };
        img.vtables = img.find_vtables();
        img.imports = img.find_imports();
        // 先整节线性反汇编找起点，再从每个起点分段重新反汇编（跳转表等夹在函数后面的数据只会弄乱它所在的那一段），
        // 用新的指令重新找起点，直到起点不再变。
        let mut starts: Vec<u32> = Vec::new();
        for _ in 0..8 {
            img.ins = img.decode(&starts)?;
            let mut next = BTreeSet::new();
            // 只认“到得了”的指令里的 call：ret / jmp 之后到下一个跳转目标、已知起点、或 int3 填充后 16 字节对齐处之前的
            // 是夹在函数里的数据（跳转表等，BB13 4CE8FA 一带解出来的 `call 004CE962`），不算。
            let jumps: std::collections::HashSet<u32> = img
                .ins
                .iter()
                .filter(|i| {
                    matches!(i.flow_control(), iced_x86::FlowControl::ConditionalBranch | iced_x86::FlowControl::UnconditionalBranch)
                        && i.op0_kind() == OpKind::NearBranch32
                })
                .map(|i| i.near_branch32())
                .collect();
            let mut jumps = jumps;
            // 跳转表 `jmp [r*4+表]` 的各项（switch 的分支）也是跳转目标
            for i in &img.ins {
                if i.flow_control() == iced_x86::FlowControl::IndirectBranch
                    && i.op0_kind() == OpKind::Memory
                    && i.memory_index_scale() == 4
                    && i.memory_base() == iced_x86::Register::None
                {
                    let t = i.memory_displacement32();
                    for x in 0..256u32 {
                        let Some(addr) = t.checked_add(4 * x) else { break };
                        match img.u32(addr) {
                            Some(a) if img.is_code(a) => {
                                jumps.insert(a);
                            }
                            _ => break,
                        }
                    }
                }
            }
            let known: std::collections::HashSet<u32> = starts.iter().copied().collect();
            let mut live = true;
            let mut prev: Option<&Instruction> = None;
            for i in &img.ins {
                let ip = i.ip32();
                let padded = prev
                    .is_some_and(|p| matches!(p.mnemonic(), Mnemonic::Int3 | Mnemonic::Ret) || p.flow_control() == iced_x86::FlowControl::UnconditionalBranch);
                if jumps.contains(&ip) || known.contains(&ip) || (ip % 16 == 0 && padded) || prev.is_none_or(|p| p.next_ip32() != ip) {
                    live = true;
                }
                if live && i.mnemonic() == Mnemonic::Call && i.op0_kind() == OpKind::NearBranch32 && img.is_code(i.near_branch32()) {
                    next.insert(i.near_branch32());
                }
                if matches!(
                    i.flow_control(),
                    iced_x86::FlowControl::Return | iced_x86::FlowControl::UnconditionalBranch | iced_x86::FlowControl::IndirectBranch
                ) {
                    live = false;
                }
                prev = Some(i);
            }
            for &vt in img.vtables.keys() {
                let mut at = vt;
                // 虚表项：函数起点按 16 字节对齐（MSVC 的固定规律），或本身就是 call 的目标、增量链接的 `jmp` 转跳；
                // 不合的（紧跟在虚表后面的字符串之类，如 BB12 的 "BGM" = 004D4742）不是虚表项，虚表到此为止。
                while let Some(f) = img.u32(at).filter(|&f| img.is_code(f) && (f % 16 == 0 || next.contains(&f) || img.read(f, 1) == Some(0xE9))) {
                    next.insert(f);
                    let Some(next_at) = at.checked_add(4) else { break };
                    at = next_at;
                }
            }
            // 增量链接的转跳（起点就是一条 `jmp rel32`，HTP 那样的调试版）：跳到的地方也是函数起点
            let thunks: Vec<u32> = next
                .iter()
                .filter_map(|&s| img.index(s).map(|k| &img.ins[k]))
                .filter(|i| i.mnemonic() == Mnemonic::Jmp && i.op0_kind() == OpKind::NearBranch32 && img.is_code(i.near_branch32()))
                .map(|i| i.near_branch32())
                .collect();
            next.extend(thunks);
            let next: Vec<u32> = next.into_iter().collect();
            if next == starts {
                img.starts = starts;
                return Ok(img);
            }
            starts = next;
        }
        bail!(
            "{}",
            vnab_core::tr!("代码节的函数起点反复变化，反汇编不出稳定的结果", "function starts in the code section keep changing; no stable disassembly")
        )
    }

    /// 代码节从节首和每个起点分段反汇编（分段较多时并行解码，结果顺序严格一致）。
    fn decode(&self, starts: &[u32]) -> Result<Vec<Instruction>> {
        use rayon::prelude::*;

        let mut ins = Vec::new();
        for s in self.sections.iter().filter(|s| s.code) {
            let raw = s.raw as usize;
            let raw_end = raw.checked_add(s.size as usize).context(vnab_core::tr!("代码节偏移溢出", "code section offset overflow"))?;
            let code = self.bytes.get(raw..raw_end).context(vnab_core::tr!("代码节超出文件", "code section beyond end of file"))?;
            let first = self.base.checked_add(s.va).context(vnab_core::tr!("代码节地址溢出", "code section address overflow"))?;
            let len = u32::try_from(code.len()).context(vnab_core::tr!("代码节过大", "code section too large"))?;
            let end = first.checked_add(len).context(vnab_core::tr!("代码节地址溢出", "code section address overflow"))?;
            let mut cuts: Vec<u32> = std::iter::once(first).chain(starts.iter().copied().filter(|&a| a > first && a < end)).collect();
            cuts.push(end);
            let n_segs = cuts.len().saturating_sub(1);
            if n_segs >= 64 {
                let n_chunks = (rayon::current_num_threads() * 4).clamp(1, n_segs);
                let chunk_segs = n_segs.div_ceil(n_chunks);
                let chunk_starts: Vec<usize> = (0..n_segs).step_by(chunk_segs).collect();
                let parts: Vec<Vec<Instruction>> = chunk_starts
                    .into_par_iter()
                    .map(|start_seg| {
                        let end_seg = (start_seg + chunk_segs).min(n_segs);
                        let span = (cuts[end_seg] - cuts[start_seg]) as usize;
                        let mut local = Vec::with_capacity(span / 3);
                        for k in start_seg..end_seg {
                            let piece = &code[(cuts[k] - first) as usize..(cuts[k + 1] - first) as usize];
                            let mut d = Decoder::with_ip(32, piece, u64::from(cuts[k]), DecoderOptions::NONE);
                            while d.can_decode() {
                                local.push(d.decode());
                            }
                        }
                        local
                    })
                    .collect();
                let total: usize = parts.iter().map(Vec::len).sum();
                ins.reserve(total);
                for part in parts {
                    ins.extend(part);
                }
            } else {
                ins.reserve(code.len() / 3);
                for w in cuts.windows(2) {
                    let piece = &code[(w[0] - first) as usize..(w[1] - first) as usize];
                    let mut d = Decoder::with_ip(32, piece, u64::from(w[0]), DecoderOptions::NONE);
                    while d.can_decode() {
                        ins.push(d.decode());
                    }
                }
            }
        }
        Ok(ins)
    }

    fn section(&self, va: u32) -> Option<&Section> {
        let rva = va.checked_sub(self.base)?;
        self.sections.iter().find(|s| rva >= s.va && rva - s.va < s.vsize.max(s.size))
    }

    pub fn is_code(&self, va: u32) -> bool {
        self.section(va).is_some_and(|s| s.code)
    }

    /// 在数据节（不是代码节）里、文件里有内容的地址。
    pub fn is_data(&self, va: u32) -> bool {
        self.section(va).is_some_and(|s| !s.code) && self.offset(va).is_some()
    }

    pub fn offset(&self, va: u32) -> Option<usize> {
        let s = self.section(va)?;
        let d = va.checked_sub(self.base)?.checked_sub(s.va)?;
        (d < s.size).then(|| s.raw.checked_add(d).map(|v| v as usize)).flatten()
    }

    /// 文件偏移 → 虚拟地址（[`Self::offset`] 的逆操作）。
    pub fn va_of(&self, off: usize) -> Option<u32> {
        for s in &self.sections {
            let raw = s.raw as usize;
            let end = raw.checked_add(s.size as usize)?;
            if off >= raw && off < end {
                let d = u32::try_from(off - raw).ok()?;
                return self.base.checked_add(s.va)?.checked_add(d);
            }
        }
        None
    }

    pub fn u32(&self, va: u32) -> Option<u32> {
        let o = self.offset(va)?;
        let end = o.checked_add(4)?;
        self.bytes.get(o..end).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }

    pub fn i32(&self, va: u32) -> Option<i32> {
        self.u32(va).map(|v| v as i32)
    }

    /// 数据节里 `va` 起的 NUL 结尾字节串。
    pub fn c_string(&self, va: u32) -> Option<&[u8]> {
        if !self.is_data(va) {
            return None;
        }
        let o = self.offset(va)?;
        let rest = self.bytes.get(o..)?;
        let end = rest.iter().position(|&b| b == 0)?;
        Some(&rest[..end])
    }

    /// 文件里 `va` 起 `size`（1、2、4）个字节的小端整数（数据节或代码节）。
    pub fn read(&self, va: u32, size: usize) -> Option<u32> {
        let o = self.offset(va)?;
        let end = o.checked_add(size)?;
        let b = self.bytes.get(o..end)?;
        Some(b.iter().rev().fold(0u32, |a, &x| (a << 8) | u32::from(x)))
    }

    /// 可写的节（.data 之类）。
    pub fn writable(&self, va: u32) -> bool {
        self.section(va).is_some_and(|s| s.writable)
    }

    /// 起点正好是 `va` 的函数（指令下标范围）。
    pub fn function_at(&self, va: u32) -> Option<std::ops::Range<usize>> {
        self.starts.binary_search(&va).ok()?;
        self.function(va)
    }

    /// 全部函数起点。
    pub fn starts(&self) -> &[u32] {
        &self.starts
    }

    /// 虚表地址 → RTTI 类型名。
    pub fn vtable_class(&self, vt: u32) -> Option<&str> {
        self.vtables.get(&vt).map(String::as_str)
    }

    /// 虚表所属类的全部基类（含自己）：COL +10h 的类层次描述 → 基类数组（每项 +0 是类型描述）。
    pub fn vtable_bases(&self, vt: u32) -> Vec<String> {
        let mut out = Vec::new();
        let Some(col) = vt.checked_sub(4).and_then(|a| self.u32(a)) else { return out };
        let Some(chd) = col.checked_add(16).and_then(|a| self.u32(a)) else { return out };
        let (Some(n), Some(arr)) = (chd.checked_add(8).and_then(|a| self.u32(a)), chd.checked_add(12).and_then(|a| self.u32(a))) else {
            return out;
        };
        for k in 0..n.min(64) {
            let Some(bcd) = arr.checked_add(4 * k).and_then(|a| self.u32(a)) else { break };
            let Some(td) = self.u32(bcd) else { break };
            if let Some(name) = td.checked_add(8).and_then(|a| self.c_string(a))
                && let Some(x) = name.strip_prefix(b".?AV").or_else(|| name.strip_prefix(b".?AU")).and_then(|x| x.strip_suffix(b"@@"))
            {
                out.push(String::from_utf8_lossy(x).into_owned());
            }
        }
        out
    }

    /// 数据节里按 4 字节对齐、内容正好是这几个 dword 的地址。
    pub fn find_dwords(&self, pat: &[u32]) -> Vec<u32> {
        let needle: Vec<u8> = pat.iter().flat_map(|v| v.to_le_bytes()).collect();
        let mut out = Vec::new();
        for s in self.sections.iter().filter(|s| !s.code) {
            let Some(sec_va) = self.base.checked_add(s.va) else { continue };
            let Some(data) = self.bytes.get(s.raw as usize..(s.raw as usize).saturating_add(s.size as usize)) else { continue };
            if needle.is_empty() {
                let mut o = 0usize;
                while o <= data.len() {
                    if let Some(va) = u32::try_from(o).ok().and_then(|d| sec_va.checked_add(d)) {
                        out.push(va);
                    }
                    o += 4;
                }
                continue;
            }
            let mut pos = 0usize;
            while pos + needle.len() <= data.len() {
                let Some(rel) = vnab_core::search::find_bytes_first(&data[pos..], &needle, false) else { break };
                let hit = pos + rel;
                if hit.is_multiple_of(4)
                    && let Some(va) = u32::try_from(hit).ok().and_then(|d| sec_va.checked_add(d))
                {
                    out.push(va);
                }
                let Some(next_pos) = hit.checked_add(1).and_then(|v| v.checked_next_multiple_of(4)) else { break };
                pos = next_pos;
            }
        }
        out
    }

    /// 数据节里按 4 字节对齐存着的、指向数据节的值（数据里的指针）。
    pub fn data_pointers(&self) -> Vec<u32> {
        let mut out = Vec::new();
        for s in self.sections.iter().filter(|s| !s.code) {
            let Some(data) = self.bytes.get(s.raw as usize..(s.raw as usize).saturating_add(s.size as usize)) else { continue };
            for c in data.as_chunks::<4>().0 {
                let v = u32::from_le_bytes(*c);
                if self.is_data(v) {
                    out.push(v);
                }
            }
        }
        out
    }

    /// 各节里按 4 字节对齐存着的、指向代码节的值（函数指针表、初始化函数表里的；有的编译器把初始化表放在代码节开头）。
    pub fn data_pointers_to_code(&self) -> Vec<u32> {
        let mut out = Vec::new();
        for s in &self.sections {
            let Some(data) = self.bytes.get(s.raw as usize..(s.raw as usize).saturating_add(s.size as usize)) else { continue };
            for c in data.as_chunks::<4>().0 {
                let v = u32::from_le_bytes(*c);
                if self.is_code(v) {
                    out.push(v);
                }
            }
        }
        out
    }

    /// 被引用的全部数据地址（表的引用边界用）：代码里的操作数和数据节里存的指针。
    /// 循环的结束指针不算：`cmp r, 地址` 而前面 4 条内有 `add r, 步长` / `inc r`（指针按步长走、和“表尾 + 1 项”比较，
    /// 不读那个地址；BB11 4F38C4 `add eax,18h; …; cmp eax,568C0Ch` 是另一张表某个字段的走法，568C0C 落在日期名字表中间）。
    pub fn data_refs(&self) -> BTreeSet<u32> {
        let mut out: BTreeSet<u32> = BTreeSet::new();
        for (k, i) in self.ins.iter().enumerate() {
            let end_ptr = i.mnemonic() == Mnemonic::Cmp
                && i.op0_kind() == OpKind::Register
                && i.op1_kind() == OpKind::Immediate32
                && self.ins[k.saturating_sub(4)..k].iter().any(|p| {
                    p.op0_kind() == OpKind::Register
                        && p.op0_register().full_register32() == i.op0_register().full_register32()
                        && (p.mnemonic() == Mnemonic::Inc
                            || (p.mnemonic() == Mnemonic::Add && matches!(p.op1_kind(), OpKind::Immediate8to32 | OpKind::Immediate32)))
                });
            if end_ptr {
                continue;
            }
            out.extend(operands(i).into_iter().filter(|&v| self.is_data(v)));
        }
        out.extend(self.data_pointers());
        out
    }

    /// 指令下标（`ip` 正好是一条指令的起点）。
    pub fn index(&self, ip: u32) -> Option<usize> {
        self.ins.binary_search_by_key(&ip, |i| i.ip32()).ok()
    }

    /// 包含 `ip` 的函数：指令下标的范围。
    pub fn function(&self, ip: u32) -> Option<std::ops::Range<usize>> {
        let k = self.starts.partition_point(|&s| s <= ip).checked_sub(1)?;
        let start = self.index(self.starts[k])?;
        let end = match self.starts.get(k + 1) {
            Some(&n) => self.index(n)?,
            None => self.ins.len(),
        };
        Some(start..end)
    }

    /// 数据节里内容正好是 `text`（加 NUL）的所有地址里，被代码当立即数或地址引用的那些指令下标。
    pub fn string_users(&self, text: &[u8]) -> Vec<usize> {
        let mut needle = text.to_vec();
        needle.push(0);
        let mut vas = BTreeSet::new();
        for s in self.sections.iter().filter(|s| !s.code) {
            let Some(sec_va) = self.base.checked_add(s.va) else { continue };
            let Some(data) = self.bytes.get(s.raw as usize..(s.raw as usize).saturating_add(s.size as usize)) else { continue };
            let mut at = 0;
            while let Some(p) = data.get(at..).and_then(|d| vnab_core::search::find_bytes_first(d, &needle, false)) {
                if let Some(va) = u32::try_from(at + p).ok().and_then(|d| sec_va.checked_add(d)) {
                    vas.insert(va);
                }
                at += p + 1;
            }
        }
        (0..self.ins.len()).filter(|&k| operands(&self.ins[k]).iter().any(|v| vas.contains(v))).collect()
    }

    /// RTTI 类型名为 `class` 的虚表。
    /// 全部虚表：(地址, RTTI 类型名)，按地址排。
    pub fn all_vtables(&self) -> Vec<(u32, &str)> {
        let mut v: Vec<(u32, &str)> = self.vtables.iter().map(|(&a, n)| (a, n.as_str())).collect();
        v.sort_unstable();
        v
    }

    pub fn class_vtables(&self, class: &str) -> Vec<u32> {
        let mut v: Vec<u32> = self.vtables.iter().filter(|(_, n)| n.as_str() == class).map(|(&a, _)| a).collect();
        v.sort_unstable();
        v
    }

    /// 把虚表地址写进对象的指令（`mov dword ptr [..], 虚表`）：构造、析构函数里才有。
    pub fn vtable_writes(&self, vt: u32) -> Vec<usize> {
        (0..self.ins.len())
            .filter(|&k| {
                let i = &self.ins[k];
                i.mnemonic() == Mnemonic::Mov && i.op0_kind() == OpKind::Memory && i.op1_kind() == OpKind::Immediate32 && i.immediate32() == vt
            })
            .collect()
    }

    /// 写类 `class` 的虚表的函数（构造 / 析构，以及就地构造它的函数），按起点排好、不重复。
    pub fn class_writers(&self, class: &str) -> Vec<std::ops::Range<usize>> {
        let mut out: Vec<std::ops::Range<usize>> = Vec::new();
        for vt in self.class_vtables(class) {
            for k in self.vtable_writes(vt) {
                if let Some(f) = self.function(self.ins[k].ip32())
                    && !out.contains(&f)
                {
                    out.push(f);
                }
            }
        }
        out.sort_by_key(|r| r.start);
        out
    }

    /// RTTI：完整对象定位符（COL，签名 0）→ 类型描述（名字在 +8）；虚表就在指向 COL 的那个 dword 后面。
    fn find_vtables(&self) -> HashMap<u32, String> {
        let mut out = HashMap::new();
        for s in self.sections.iter().filter(|s| !s.code) {
            let Some(sec_va) = self.base.checked_add(s.va) else { continue };
            let Some(data) = self.bytes.get(s.raw as usize..(s.raw as usize).saturating_add(s.size as usize)) else { continue };
            for o in (0..data.len().saturating_sub(8)).step_by(4) {
                let col = u32::from_le_bytes([data[o], data[o + 1], data[o + 2], data[o + 3]]);
                let next = u32::from_le_bytes([data[o + 4], data[o + 5], data[o + 6], data[o + 7]]);
                if !self.is_code(next) {
                    continue;
                }
                if let Some(name) = self.col_name(col)
                    && let Some(vt) = u32::try_from(o).ok().and_then(|d| sec_va.checked_add(d)).and_then(|v| v.checked_add(4))
                {
                    out.insert(vt, name);
                }
            }
        }
        out
    }

    /// 导入表（数据目录第 1 项）：每个 DLL 的名字、导入名表（没有就用 IAT 本身）里的每一项。
    fn find_imports(&self) -> HashMap<u32, (String, String)> {
        let mut out = HashMap::new();
        let Some(pe) = self.file_u32(0x3C).map(|v| v as usize) else { return out };
        // PE32 的数据目录在可选头 +96，第 1 项是导入表。
        if pe.checked_add(26).and_then(|end| self.bytes.get(pe + 24..end)) != Some(&[0x0B, 0x01][..]) {
            return out;
        }
        let Some(dir) = pe.checked_add(24 + 96 + 8).and_then(|o| self.file_u32(o)).filter(|&d| d != 0) else { return out };
        let at = |rva: u32| self.offset(self.base.wrapping_add(rva));
        let Some(mut d) = at(dir) else { return out };
        for _ in 0..4096 {
            let (Some(ilt), Some(name), Some(iat)) =
                (self.file_u32(d), d.checked_add(12).and_then(|o| self.file_u32(o)), d.checked_add(16).and_then(|o| self.file_u32(o)))
            else {
                break;
            };
            if name == 0 || iat == 0 {
                break;
            }
            let dll = at(name).map(|o| self.file_cstr(o)).unwrap_or_default();
            let Some(mut t) = at(if ilt != 0 { ilt } else { iat }) else { break };
            for k in 0..65536u32 {
                let Some(e) = self.file_u32(t).filter(|&e| e != 0) else { break };
                let func = if e & 0x8000_0000 != 0 { format!("#{}", e & 0xFFFF) } else { at(e.wrapping_add(2)).map(|o| self.file_cstr(o)).unwrap_or_default() };
                out.insert(self.base.wrapping_add(iat).wrapping_add(k.wrapping_mul(4)), (dll.clone(), func));
                let Some(next_t) = t.checked_add(4) else { break };
                t = next_t;
            }
            let Some(next_d) = d.checked_add(20) else { break };
            d = next_d;
        }
        out
    }

    fn file_u32(&self, o: usize) -> Option<u32> {
        let end = o.checked_add(4)?;
        self.bytes.get(o..end).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }

    fn file_cstr(&self, o: usize) -> String {
        let rest = self.bytes.get(o..).unwrap_or_default();
        let end = rest.iter().position(|&c| c == 0).unwrap_or(rest.len()).min(256);
        String::from_utf8_lossy(&rest[..end]).into_owned()
    }

    /// IAT 里 `slot` 那一项导入的 (DLL 名, 函数名)。
    pub fn import(&self, slot: u32) -> Option<(&str, &str)> {
        self.imports.get(&slot).map(|(d, f)| (d.as_str(), f.as_str()))
    }

    /// 映像的载入地址。
    pub fn base(&self) -> u32 {
        self.base
    }

    /// 整个文件的字节。
    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }

    /// 从 `va` 起到所在节末尾的文件字节（代码节也算）；文件里没有内容的是 None。
    pub fn file_at(&self, va: u32) -> Option<&[u8]> {
        let s = self.section(va)?;
        let o = self.offset(va)?;
        let end = (s.raw as usize).saturating_add(s.size as usize).min(self.bytes.len());
        self.bytes.get(o..end)
    }

    /// 可执行的节：(虚拟地址, 虚拟大小, 文件里的字节)。
    pub fn code_sections(&self) -> Vec<(u32, u32, &[u8])> {
        self.sections
            .iter()
            .filter(|s| s.code)
            .map(|s| {
                let raw = s.raw as usize;
                let end = raw.saturating_add(s.size as usize).min(self.bytes.len());
                (self.base.wrapping_add(s.va), s.vsize, self.bytes.get(raw.min(end)..end).unwrap_or_default())
            })
            .collect()
    }

    fn col_name(&self, col: u32) -> Option<String> {
        if !self.is_data(col) || self.u32(col)? != 0 {
            return None;
        }
        let td = col.checked_add(12).and_then(|a| self.u32(a))?;
        let name = self.c_string(td.checked_add(8)?)?;
        let name = name.strip_prefix(b".?AV").or_else(|| name.strip_prefix(b".?AU"))?.strip_suffix(b"@@")?;
        std::str::from_utf8(name).ok().map(str::to_owned)
    }
}

/// 指令操作数里的立即数与内存位移（栈数组，最多 5 个，零堆分配）。
#[derive(Debug, Clone, Copy, Default)]
pub struct Operands {
    buf: [u32; 5],
    len: usize,
}

impl std::ops::Deref for Operands {
    type Target = [u32];

    fn deref(&self) -> &[u32] {
        &self.buf[..self.len]
    }
}

impl IntoIterator for Operands {
    type Item = u32;
    type IntoIter = std::iter::Take<std::array::IntoIter<u32, 5>>;

    fn into_iter(self) -> Self::IntoIter {
        self.buf.into_iter().take(self.len)
    }
}

impl<'a> IntoIterator for &'a Operands {
    type Item = &'a u32;
    type IntoIter = std::slice::Iter<'a, u32>;

    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}

/// 指令里的立即数、内存位移（零堆分配栈数组）。
pub fn operands(i: &Instruction) -> Operands {
    let mut out = Operands::default();
    for k in 0..i.op_count() {
        let val = match i.op_kind(k) {
            OpKind::Immediate32 | OpKind::Immediate8to32 => Some(i.immediate32()),
            OpKind::Memory => Some(i.memory_displacement32()),
            _ => None,
        };
        if let Some(v) = val
            && out.len < out.buf.len()
        {
            out.buf[out.len] = v;
            out.len += 1;
        }
    }
    out
}

fn headers(exe: &[u8]) -> Option<(u32, Vec<Section>)> {
    let u16_at = |o: usize| o.checked_add(2).and_then(|e| exe.get(o..e)).map(|b| u16::from_le_bytes([b[0], b[1]]));
    let u32_at = |o: usize| o.checked_add(4).and_then(|e| exe.get(o..e)).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]));
    if exe.get(..2)? != b"MZ" {
        return None;
    }
    let pe = u32_at(0x3C)? as usize;
    if exe.get(pe..pe.checked_add(4)?)? != b"PE\0\0" || u16_at(pe.checked_add(4)?)? != 0x14C {
        return None;
    }
    let count = usize::from(u16_at(pe.checked_add(6)?)?);
    let optional = usize::from(u16_at(pe.checked_add(20)?)?);
    if optional < 32 {
        return None;
    }
    let opt = pe.checked_add(24)?;
    let base = u32_at(opt.checked_add(28)?)?;
    let table = opt.checked_add(optional)?;
    let table_end = table.checked_add(count.checked_mul(40)?)?;
    if table_end > exe.len() {
        return None;
    }
    let sections = (0..count)
        .map(|i| {
            let s = table.checked_add(i.checked_mul(40)?)?;
            // 可执行（IMAGE_SCN_MEM_EXECUTE）的节当代码。
            Some(Section {
                va: u32_at(s.checked_add(12)?)?,
                vsize: u32_at(s.checked_add(8)?)?,
                raw: u32_at(s.checked_add(20)?)?,
                size: u32_at(s.checked_add(16)?)?,
                code: u32_at(s.checked_add(36)?)? & 0x2000_0000 != 0,
                writable: u32_at(s.checked_add(36)?)? & 0x8000_0000 != 0,
            })
        })
        .collect::<Option<_>>()?;
    Some((base, sections))
}

/// 文件里有没有类 `class` 的 RTTI 类型名（`.?AV<class>@@`）；只看名字，不解析 PE。
pub fn has_class(exe: &[u8], class: &str) -> bool {
    let needle = format!(".?AV{class}@@\0");
    vnab_core::search::find_bytes_first(exe, needle.as_bytes(), false).is_some()
}
