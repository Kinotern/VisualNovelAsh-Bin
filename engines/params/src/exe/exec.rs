//! 按路径执行一个函数（静态，不运行程序）：寄存器、栈上变量、堆上新建的对象、标志位能算出具体值就算，
//! 算不出就是“未知”；只读的表（数据节里的静态数据）按文件内容读。条件跳转的条件算得出就只走一边，算不出两边都走；
//! 同一位置的状态在不矛盾时合并（不同的地方变成未知），所以循环按真实的计数展开，
//! 由代码自己的条件（`cmp i, 5`、`cmp j, [表+4]`、倒数计数、指针走到头……）停下来。
//!
//! 记下的是对指定函数（控件工厂、各控件的创建函数……）的调用、当时栈上的参数，
//! 以及参数指向的栈上 / 堆上对象的内容（运行时拼出来的描述符）。
//!
//! 约定（都是 MSVC 32 位代码的固定规律，样本里逐一核对过）：
//! - 栈地址用“相对函数入口时 esp 的偏移”表示（入口时 `[esp]` 是返回地址，`[esp+4]` 起是参数）；
//! - 被调函数按它自己的 `ret N` 弹参数；间接调用、导入函数弹多少不知道时，回到上一次调用之后的栈位置
//!   （调用之间只会为这次调用压参数）；后面紧跟 `add esp, N` 的是 cdecl，由那条指令弹；
//! - 作为这次调用的参数或 `this` 传进去的栈 / 堆地址，调用后从那个地址起、到被调函数经这个指针写到的最远处变成未知
//!   （`Exec::extent`；看不清的算 12 字节），栈上的对象不越过本函数直接访问的下一个栈变量；
//! - 分配函数（`push 大小; call F; add esp, 4` 之后往返回的地址里写虚表的 F，即 operator new）返回一个新的堆对象，
//!   以调用处区分；
//! - 可写节里的全局变量：用绝对地址读、而代码里有直接写这个地址的指令时，当未知（运行时会变）；
//!   其余（下标、指针读的表，没有人写的全局）按文件里的初值读。

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use anyhow::{Result, bail};
use iced_x86::{ConditionCode, FlowControl, Instruction, Mnemonic, OpKind, Register};

use super::image::Image;

/// 一个值：具体的数、栈地址（相对入口 esp）、`this` + 偏移、堆对象（分配处的指令下标）+ 偏移、未知。
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, PartialOrd, Ord)]
pub enum V {
    K(u32),
    S(i32),
    T(i32),
    H(u32, i32),
    U,
}

use V::{H, K, S, T, U};

impl V {
    fn add(self, o: V) -> V {
        match (self, o) {
            (K(a), K(b)) => K(a.wrapping_add(b)),
            (S(a), K(b)) | (K(b), S(a)) => S(a.wrapping_add(b as i32)),
            (T(a), K(b)) | (K(b), T(a)) => T(a.wrapping_add(b as i32)),
            (H(h, a), K(b)) | (K(b), H(h, a)) => H(h, a.wrapping_add(b as i32)),
            _ => U,
        }
    }
    fn sub(self, o: V) -> V {
        match (self, o) {
            (K(a), K(b)) => K(a.wrapping_sub(b)),
            (S(a), K(b)) => S(a.wrapping_sub(b as i32)),
            (S(a), S(b)) => K(a.wrapping_sub(b) as u32),
            (T(a), K(b)) => T(a.wrapping_sub(b as i32)),
            (H(h, a), K(b)) => H(h, a.wrapping_sub(b as i32)),
            _ => U,
        }
    }
    /// 加一个常数偏移。
    pub fn add_k(self, n: u32) -> V {
        self.add(K(n))
    }
    fn known(self) -> bool {
        self != U
    }
    pub fn k(self) -> Option<u32> {
        match self {
            K(v) => Some(v),
            _ => None,
        }
    }
    /// 可读写的内存位置：(区域, 偏移)，区域 0 是栈，其余是堆对象（分配处 + 1）。
    pub fn place(self) -> Option<(u32, i32)> {
        match self {
            S(o) => Some((0, o)),
            H(h, o) => Some((h + 1, o)),
            _ => None,
        }
    }
}

#[derive(Clone, PartialEq, Eq, Hash, Debug)]
struct State {
    regs: [V; 8],
    /// SSE 寄存器（每个 4 个 dword）。
    xmm: [[V; 4]; 8],
    /// 栈和堆对象：(区域, 偏移) → 4 字节的值（未知的不存）。
    mem: BTreeMap<(u32, i32), V>,
    /// CF、ZF、SF、OF。
    flags: [Option<bool>; 4],
    /// 上一次调用之后的 esp。
    mark: V,
}

/// 写过的全局变量（可写节里的绝对地址）在 mem 里的区域号。
pub const GLOBAL: u32 = u32::MAX;
const ESP: usize = 4;
const EBP: usize = 5;

fn reg_index(r: Register) -> Option<usize> {
    let f = r.full_register32();
    if !f.is_gpr32() {
        return None;
    }
    Some(f as usize - Register::EAX as usize)
}

fn xmm_index(r: Register) -> Option<usize> {
    r.is_xmm().then(|| r as usize - Register::XMM0 as usize).filter(|&x| x < 8)
}

fn mask(size: usize) -> u32 {
    if size >= 4 { u32::MAX } else { (1u32 << (size * 8)) - 1 }
}

impl State {
    fn entry() -> Self {
        let mut regs = [U; 8];
        regs[ESP] = S(0);
        regs[1] = T(0);
        State { regs, xmm: [[U; 4]; 8], mem: BTreeMap::new(), flags: [None; 4], mark: S(0) }
    }

    fn reg(&self, r: Register) -> V {
        let Some(i) = reg_index(r) else { return U };
        let v = self.regs[i];
        match (v, r.size()) {
            (_, 4) => v,
            (K(x), 2) => K(x & 0xFFFF),
            (K(x), 1) if matches!(r, Register::AH | Register::CH | Register::DH | Register::BH) => K((x >> 8) & 0xFF),
            (K(x), 1) => K(x & 0xFF),
            _ => U,
        }
    }

    fn set_reg(&mut self, r: Register, v: V) {
        let Some(i) = reg_index(r) else { return };
        self.regs[i] = match (r.size(), self.regs[i], v) {
            (4, _, v) => v,
            (2, K(old), K(x)) => K((old & 0xFFFF_0000) | (x & 0xFFFF)),
            (1, K(old), K(x)) if matches!(r, Register::AH | Register::CH | Register::DH | Register::BH) => K((old & 0xFFFF_00FF) | ((x & 0xFF) << 8)),
            (1, K(old), K(x)) => K((old & 0xFFFF_FF00) | (x & 0xFF)),
            _ => U,
        };
    }

    fn clear_overlap(&mut self, r: u32, off: i32, end: i32) {
        let lo = off.saturating_sub(3);
        if lo >= end {
            return;
        }
        loop {
            let mut buf = [(0u32, 0i32); 4];
            let mut count = 0;
            for (&k, _) in self.mem.range((r, lo)..(r, end)) {
                if k.1.saturating_add(4) > off {
                    buf[count] = k;
                    count += 1;
                    if count == buf.len() {
                        break;
                    }
                }
            }
            if count == 0 {
                break;
            }
            for k in &buf[..count] {
                self.mem.remove(k);
            }
        }
    }

    fn write(&mut self, (r, off): (u32, i32), size: usize, v: V) {
        let end = off.saturating_add(i32::try_from(size).unwrap_or(i32::MAX));
        self.clear_overlap(r, off, end);
        if size == 4 && v.known() {
            self.mem.insert((r, off), v);
        } else if r == GLOBAL {
            // 全局变量写成未知也要记下（不能退回文件里的初值）
            self.mem.insert((r, off), U);
        }
    }

    fn read(&self, (r, off): (u32, i32), size: usize) -> V {
        if size == 4 {
            return self.mem.get(&(r, off)).copied().unwrap_or(U);
        }
        let end = off.saturating_add(i32::try_from(size).unwrap_or(i32::MAX));
        for k in off.saturating_sub(3)..=off {
            if let Some(&K(x)) = self.mem.get(&(r, k))
                && end <= k.saturating_add(4)
            {
                return K((x >> ((off - k) * 8)) & mask(size));
            }
        }
        U
    }

    /// 从 `(r, off)` 起 `n` 字节变成未知。
    fn forget(&mut self, (r, off): (u32, i32), n: i32) {
        if n <= 0 {
            return;
        }
        self.clear_overlap(r, off, off.saturating_add(n));
    }

    /// 不矛盾（假定调用者已通过计数器分桶保证 `counters` 相等）：每处相等或有一边未知。
    fn compatible_body(&self, o: &State) -> bool {
        let ok = |a: V, b: V| a == b || !a.known() || !b.known();
        if !self.regs.iter().zip(&o.regs).all(|(&a, &b)| ok(a, b)) || !ok(self.mark, o.mark) {
            return false;
        }
        if !self.xmm.iter().flatten().zip(o.xmm.iter().flatten()).all(|(&a, &b)| ok(a, b)) {
            return false;
        }
        for (k, &a) in &self.mem {
            if !ok(a, o.mem.get(k).copied().unwrap_or(U)) {
                return false;
            }
        }
        self.flags.iter().zip(&o.flags).all(|(a, b)| a == b || a.is_none() || b.is_none())
    }

    fn merge(&self, o: &State) -> State {
        let pick = |a: V, b: V| if a == b { a } else { U };
        let mut regs = [U; 8];
        for (i, r) in regs.iter_mut().enumerate() {
            *r = pick(self.regs[i], o.regs[i]);
        }
        let mut xmm = [[U; 4]; 8];
        for (i, x) in xmm.iter_mut().enumerate() {
            for (j, d) in x.iter_mut().enumerate() {
                *d = pick(self.xmm[i][j], o.xmm[i][j]);
            }
        }
        let mem = self.mem.iter().filter_map(|(k, &a)| (o.mem.get(k) == Some(&a)).then_some((*k, a))).collect();
        let mut flags = [None; 4];
        for (i, f) in flags.iter_mut().enumerate() {
            *f = if self.flags[i] == o.flags[i] { self.flags[i] } else { None };
        }
        State { regs, xmm, mem, flags, mark: pick(self.mark, o.mark) }
    }

    fn push(&mut self, v: V) {
        let sp = self.regs[ESP].sub(K(4));
        self.regs[ESP] = sp;
        if let S(o) = sp {
            self.write((0, o), 4, v);
        }
    }

    fn pop(&mut self) -> V {
        let sp = self.regs[ESP];
        let v = match sp {
            S(o) => self.read((0, o), 4),
            _ => U,
        };
        self.regs[ESP] = sp.add(K(4));
        v
    }
}

/// 一次被记下的调用：调用指令的地址、栈上的参数（第一个参数在前）、`ecx`，
/// 以及有参数指向栈 / 堆时，当时栈和堆对象的全部内容（运行时拼出的描述符从这里读）。
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Call {
    pub at: u32,
    pub target: u32,
    pub ecx: V,
    pub args: Vec<V>,
    pub mem: BTreeMap<(u32, i32), V>,
}

impl Call {
    /// 调用时指针 `p` + `off` 处的 dword（`p` 指向栈或堆对象；别的都是未知）。
    pub fn deref(&self, p: V, off: i32) -> V {
        match (p, p.place()) {
            (_, Some((r, o))) => self.mem.get(&(r, o + off)).copied().unwrap_or(U),
            (K(a), None) => self.mem.get(&(GLOBAL, a as i32 + off)).copied().unwrap_or(U),
            _ => U,
        }
    }
}

/// 借用外部预计算的只读集合或自持一份（零拷贝复用 [`super::Analysis`]，同时保持 [`Exec::new`] 独立可用）。
enum MaybeRef<'a, T> {
    Borrowed(&'a T),
    #[cfg(test)]
    Owned(T),
}

impl<T> std::ops::Deref for MaybeRef<'_, T> {
    type Target = T;
    fn deref(&self) -> &T {
        match self {
            MaybeRef::Borrowed(r) => r,
            #[cfg(test)]
            MaybeRef::Owned(o) => o,
        }
    }
}

/// 执行器：一个程序共用（缓存被调函数弹几个参数、全局变量的写入点、分配函数）。
pub struct Exec<'a> {
    img: &'a Image,
    targets: MaybeRef<'a, HashSet<u32>>,
    /// 代码里用绝对地址直接写过的数据地址。
    stored: MaybeRef<'a, HashSet<u32>>,
    /// 分配函数（operator new）。
    allocators: MaybeRef<'a, HashSet<u32>>,
    /// 抛异常的函数（_CxxThrowException）：不返回。
    throwers: MaybeRef<'a, HashSet<u32>>,
    pops: std::cell::RefCell<HashMap<u32, Pops>>,
    extents: std::cell::RefCell<HashMap<(u32, i32), i32>>,
}

#[derive(Clone, Copy, Debug)]
enum Pops {
    /// `ret N`
    Bytes(u32),
    /// 不返回（没有 ret，也不跳到别处）
    Never,
    /// 不知道（导入函数的转跳、尾跳）
    Unknown,
}

/// 每个位置最多保留几个状态（再多就合并成一个，循环计数变未知）。
const STATES_PER_PC: usize = 1024;
/// 一个函数最多执行多少条指令。
const STEPS: usize = 6_000_000;

/// 分配函数：`push 立即数; call F; add esp, 4`（push 和 call 之间最多隔两条不压栈、不调用的指令）之后（中间只隔判空），
/// 往 F 返回的地址（eax）里写虚表。
pub fn allocators(img: &Image) -> HashSet<u32> {
    let mut out = HashSet::new();
    for k in 3..img.ins.len().saturating_sub(8) {
        let (c, a) = (&img.ins[k], &img.ins[k + 1]);
        let pushed = (k - 3..k).rev().find(|&j| {
            let p = &img.ins[j];
            p.mnemonic() == Mnemonic::Push || p.flow_control() != FlowControl::Next
        });
        let Some(j) = pushed else { continue };
        let p = &img.ins[j];
        if p.mnemonic() != Mnemonic::Push
            || !matches!(p.op0_kind(), OpKind::Immediate8to32 | OpKind::Immediate32)
            || c.mnemonic() != Mnemonic::Call
            || c.op0_kind() != OpKind::NearBranch32
            || a.mnemonic() != Mnemonic::Add
            || a.op0_kind() != OpKind::Register
            || a.op0_register() != Register::ESP
            || a.immediate32() != 4
        {
            continue;
        }
        for n in &img.ins[k + 2..k + 8] {
            if n.mnemonic() == Mnemonic::Mov
                && n.op0_kind() == OpKind::Memory
                && n.memory_base() == Register::EAX
                && n.memory_index() == Register::None
                && n.memory_displacement32() == 0
                && n.op1_kind() == OpKind::Immediate32
                && img.vtable_class(n.immediate32()).is_some()
            {
                out.insert(c.near_branch32());
                break;
            }
            if n.op_count() > 0
                && !matches!(n.mnemonic(), Mnemonic::Cmp | Mnemonic::Test | Mnemonic::Push)
                && n.op0_kind() == OpKind::Register
                && n.op0_register().full_register32() == Register::EAX
                || matches!(n.flow_control(), FlowControl::Call | FlowControl::Return | FlowControl::UnconditionalBranch)
            {
                break;
            }
        }
    }
    out
}

/// 抛异常的函数：第二个参数（调用前倒数第二条 push）是 MSVC 的 ThrowInfo（+0C 可捕获类型数组 → 个数 1～16、每项 +04 是 RTTI 类型描述 `.?A…`）的被调函数。
pub fn throwers(img: &Image) -> HashSet<u32> {
    let throw_info = |t: u32| -> bool {
        let Some(arr) = img.u32(t + 12).filter(|&a| img.is_data(a)) else { return false };
        let Some(n) = img.u32(arr).filter(|n| (1..=16).contains(n)) else { return false };
        (0..n).all(|x| {
            img.u32(arr + 4 + 4 * x)
                .filter(|&ct| img.is_data(ct))
                .and_then(|ct| img.u32(ct + 4))
                .and_then(|td| img.c_string(td + 8))
                .is_some_and(|name| name.starts_with(b".?A"))
        })
    };
    let mut out = HashSet::new();
    for k in 0..img.ins.len() {
        let c = &img.ins[k];
        if c.mnemonic() != Mnemonic::Call || c.op0_kind() != OpKind::NearBranch32 {
            continue;
        }
        // 往回到上一条 call / 跳转为止的压栈：第二个参数（倒数第二条 push）是 ThrowInfo
        let mut pushes = Vec::new();
        for p in img.ins[k.saturating_sub(8)..k].iter().rev() {
            if p.flow_control() != FlowControl::Next {
                break;
            }
            if p.mnemonic() == Mnemonic::Push {
                pushes.push(p);
            }
        }
        let pushed = pushes.get(1).is_some_and(|p| p.op0_kind() == OpKind::Immediate32 && img.is_data(p.immediate32()) && throw_info(p.immediate32()));
        if pushed {
            out.insert(c.near_branch32());
        }
    }
    out
}

impl<'a> Exec<'a> {
    #[cfg(test)]
    pub fn new(img: &'a Image) -> Self {
        let targets = super::table::branch_targets(img);
        let mut stored = HashSet::new();
        for i in &img.ins {
            if i.op_count() > 0
                && i.op0_kind() == OpKind::Memory
                && i.memory_base() == Register::None
                && i.memory_index() == Register::None
                && !matches!(i.mnemonic(), Mnemonic::Cmp | Mnemonic::Test | Mnemonic::Push)
            {
                stored.insert(i.memory_displacement32());
            }
        }
        Exec {
            img,
            targets: MaybeRef::Owned(targets),
            stored: MaybeRef::Owned(stored),
            allocators: MaybeRef::Owned(allocators(img)),
            throwers: MaybeRef::Owned(throwers(img)),
            pops: Default::default(),
            extents: Default::default(),
        }
    }

    /// 复用已预计算的 [`super::Analysis`]，避免重复扫描整份主程序指令。
    pub fn new_with(img: &'a Image, analysis: &'a super::Analysis) -> Self {
        Exec {
            img,
            targets: MaybeRef::Borrowed(&analysis.targets),
            stored: MaybeRef::Borrowed(&analysis.stored),
            allocators: MaybeRef::Borrowed(&analysis.allocators),
            throwers: MaybeRef::Borrowed(&analysis.throwers),
            pops: Default::default(),
            extents: Default::default(),
        }
    }

    /// 函数 `f` 的栈参数个数（`ret N` 的 N / 4；不知道的是 None）。
    pub fn arg_count(&self, f: u32) -> Option<u32> {
        match self.callee_pops(f) {
            Pops::Bytes(n) => Some(n / 4),
            _ => None,
        }
    }

    /// 函数 `f` 经参数 `param`（-1 = `this`，k = 第 k 个栈参数）指向的对象最多写到第几个字节
    /// （调用后那个栈 / 堆对象从头起这么多字节变成未知）。按指令顺序看一遍：持有这个指针的寄存器 / 栈槽、
    /// 经它们写内存的最大偏移；把它原样交给的函数（作 `this` 或栈参数）递归算；交给间接调用、`rep stos` 之类看不清的算 12 字节。
    pub fn extent(&self, f: u32, param: i32) -> i32 {
        if let Some(&n) = self.extents.borrow().get(&(f, param)) {
            return n;
        }
        self.extents.borrow_mut().insert((f, param), 12);
        let n = self.compute_extent(f, param);
        self.extents.borrow_mut().insert((f, param), n);
        n
    }

    fn compute_extent(&self, f: u32, param: i32) -> i32 {
        const UNKNOWN: i32 = 12;
        let Some(r) = self.img.function_at(f) else { return UNKNOWN };
        let mut regs: HashSet<Register> = HashSet::new();
        if param < 0 {
            regs.insert(Register::ECX);
        }
        // 栈槽用“相对入口 esp 的偏移”；delta = 当前 esp 相对入口，frame = ebp 的值（`mov ebp, esp` 之后）
        let mut slots: HashSet<i32> = HashSet::new();
        if param >= 0 {
            slots.insert(4 + 4 * param);
        }
        let (mut delta, mut frame): (i32, Option<i32>) = (0, None);
        let mut pushed: Vec<bool> = Vec::new();
        let mut ext = 0;
        for k in r {
            let i = &self.img.ins[k];
            let m = i.mnemonic();
            let held = |i: &Instruction, n: u32| i.op_kind(n) == OpKind::Register && regs.contains(&i.op_register(n).full_register32());
            let slot = |i: &Instruction| -> Option<i32> {
                if i.memory_index() != Register::None {
                    return None;
                }
                match i.memory_base() {
                    Register::ESP => Some(delta + i.memory_displacement32() as i32),
                    Register::EBP => frame.map(|b| b + i.memory_displacement32() as i32),
                    _ => None,
                }
            };
            match i.flow_control() {
                FlowControl::Call | FlowControl::IndirectCall => {
                    let direct = (i.op0_kind() == OpKind::NearBranch32).then(|| i.near_branch32());
                    // 导入函数（`call [IAT]`）和分配函数不拿 ecx 当 this
                    let import = i.op0_kind() == OpKind::Memory && i.memory_base() == Register::None && i.memory_index() == Register::None;
                    let alloc = direct.is_some_and(|g| self.allocators.contains(&g));
                    let mut uses: Vec<i32> = Vec::new();
                    if regs.contains(&Register::ECX) && !import && !alloc {
                        uses.push(-1);
                    }
                    for (j, &h) in pushed.iter().rev().enumerate() {
                        if h {
                            uses.push(j as i32);
                        }
                    }
                    for p in uses {
                        ext = ext.max(match direct {
                            Some(g) => self.extent(g, p),
                            None => UNKNOWN,
                        });
                    }
                    match direct.map(|g| self.callee_pops(g)) {
                        Some(Pops::Bytes(n)) => delta += n as i32,
                        _ => delta += 4 * pushed.len() as i32,
                    }
                    pushed.clear();
                    regs.retain(|r| !matches!(r, Register::EAX | Register::ECX | Register::EDX));
                    continue;
                }
                FlowControl::Return => continue,
                _ => {}
            }
            match m {
                Mnemonic::Push => {
                    let h = held(i, 0) || (i.op0_kind() == OpKind::Memory && slot(i).is_some_and(|s| slots.contains(&s)));
                    pushed.push(h);
                    delta -= 4;
                    continue;
                }
                Mnemonic::Pop => {
                    pushed.pop();
                    delta += 4;
                    if i.op0_kind() == OpKind::Register {
                        regs.remove(&i.op0_register().full_register32());
                    }
                    continue;
                }
                Mnemonic::Sub | Mnemonic::Add if i.op0_kind() == OpKind::Register && i.op0_register() == Register::ESP => {
                    if matches!(i.op1_kind(), OpKind::Immediate8to32 | OpKind::Immediate32) {
                        let n = i.immediate32() as i32;
                        delta += if m == Mnemonic::Add { n } else { -n };
                        if m == Mnemonic::Add {
                            for _ in 0..n / 4 {
                                pushed.pop();
                            }
                        }
                    }
                    continue;
                }
                Mnemonic::Mov
                    if i.op0_kind() == OpKind::Register
                        && i.op0_register() == Register::EBP
                        && i.op1_kind() == OpKind::Register
                        && i.op1_register() == Register::ESP =>
                {
                    frame = Some(delta);
                    continue;
                }
                _ => {}
            }
            if matches!(m, Mnemonic::Stosd | Mnemonic::Stosb | Mnemonic::Stosw | Mnemonic::Movsd | Mnemonic::Movsb | Mnemonic::Movsw)
                && regs.contains(&Register::EDI)
            {
                ext = ext.max(UNKNOWN);
            }
            if i.op_count() == 0 {
                continue;
            }
            // 经持有指针的寄存器写内存
            let writes = !matches!(m, Mnemonic::Cmp | Mnemonic::Test);
            if i.op0_kind() == OpKind::Memory && writes && regs.contains(&i.memory_base().full_register32()) && i.memory_index() == Register::None {
                ext = ext.max(i.memory_displacement32() as i32 + i.memory_size().size() as i32);
            }
            // 存进栈槽 / 从栈槽取回
            if m == Mnemonic::Mov && i.op0_kind() == OpKind::Memory {
                if let Some(s) = slot(i) {
                    if held(i, 1) {
                        slots.insert(s);
                    } else {
                        slots.remove(&s);
                    }
                }
                continue;
            }
            if i.op0_kind() == OpKind::Register && i.op0_register().is_gpr32() {
                let r0 = i.op0_register().full_register32();
                let keep = m == Mnemonic::Mov && (held(i, 1) || (i.op1_kind() == OpKind::Memory && slot(i).is_some_and(|s| slots.contains(&s))));
                if keep {
                    regs.insert(r0);
                } else if m != Mnemonic::Cmp && m != Mnemonic::Test {
                    regs.remove(&r0);
                }
            }
        }
        ext
    }

    /// 调用（第 k 条）之后弹参数的 `add esp, N` 的 N：紧跟着，或中间只隔不碰栈、不跳转的几条指令（最多 4 条）。
    fn cdecl_after(&self, k: usize) -> Option<u32> {
        for n in self.img.ins.get(k + 1..(k + 6).min(self.img.ins.len()))? {
            if n.mnemonic() == Mnemonic::Add && n.op0_kind() == OpKind::Register && n.op0_register() == Register::ESP {
                return Some(n.immediate32());
            }
            let touches_stack = matches!(n.mnemonic(), Mnemonic::Push | Mnemonic::Pop | Mnemonic::Leave)
                || (0..n.op_count()).any(|x| n.op_kind(x) == OpKind::Register && n.op_register(x) == Register::ESP);
            if n.flow_control() != FlowControl::Next || touches_stack {
                return None;
            }
        }
        None
    }

    fn callee_pops(&self, f: u32) -> Pops {
        if self.throwers.contains(&f) {
            return Pops::Never;
        }
        if let Some(&p) = self.pops.borrow().get(&f) {
            return p;
        }
        let p = self.compute_pops(f, 0);
        self.pops.borrow_mut().insert(f, p);
        p
    }

    fn compute_pops(&self, f: u32, depth: u32) -> Pops {
        let Some(r) = self.img.function_at(f).or_else(|| self.img.function(f)) else { return Pops::Unknown };
        let mut out = None;
        let mut leaves = false;
        for k in r.clone() {
            let i = &self.img.ins[k];
            match i.flow_control() {
                FlowControl::Return => {
                    let n = if i.op_count() > 0 { u32::from(i.immediate16()) } else { 0 };
                    match out {
                        None => out = Some(n),
                        Some(m) if m != n => return Pops::Unknown,
                        _ => {}
                    }
                }
                FlowControl::IndirectBranch => {
                    // 导入函数的转跳 `jmp [IAT]`
                    if i.op0_kind() == OpKind::Memory && i.memory_index() == Register::None {
                        leaves = true;
                    }
                }
                FlowControl::UnconditionalBranch if i.op0_kind() == OpKind::NearBranch32 => {
                    let t = i.near_branch32();
                    let inside = self.img.ins[r.start].ip32() <= t && r.end < self.img.ins.len() && t < self.img.ins[r.end].ip32();
                    if !inside && depth < 3 && out.is_none() && k == r.start {
                        return self.compute_pops(t, depth + 1);
                    }
                    if !inside {
                        leaves = true;
                    }
                }
                _ => {}
            }
        }
        match (out, leaves) {
            (Some(n), _) => Pops::Bytes(n),
            (None, true) => Pops::Unknown,
            (None, false) => Pops::Never,
        }
    }

    fn address(&self, s: &State, i: &Instruction) -> V {
        let mut a = K(i.memory_displacement32());
        if i.memory_base() != Register::None {
            a = a.add(s.reg(i.memory_base()));
        }
        if i.memory_index() != Register::None {
            let x = match s.reg(i.memory_index()) {
                K(v) => K(v.wrapping_mul(i.memory_index_scale())),
                v if i.memory_index_scale() == 1 => v,
                _ => U,
            };
            a = a.add(x);
        }
        a
    }

    fn read_at(&self, s: &State, a: V, size: usize, absolute: bool) -> V {
        match a {
            K(a) => {
                // 这条路上写过的全局变量
                let g = a as i32;
                let lo = g.saturating_sub(3);
                let hi = g.saturating_add(i32::try_from(size).unwrap_or(i32::MAX));
                if lo < hi && s.mem.range((GLOBAL, lo)..(GLOBAL, hi)).next().is_some() {
                    return s.read((GLOBAL, g), size);
                }
                if absolute && self.img.writable(a) && self.stored.contains(&a) {
                    return U;
                }
                self.img.read(a, size).map_or(U, K)
            }
            a => a.place().map_or(U, |p| s.read(p, size)),
        }
    }

    fn load(&self, s: &State, i: &Instruction, size: usize) -> V {
        let absolute = i.memory_base() == Register::None && i.memory_index() == Register::None;
        self.read_at(s, self.address(s, i), size, absolute)
    }

    fn operand(&self, s: &State, i: &Instruction, n: u32) -> V {
        match i.op_kind(n) {
            OpKind::Register => s.reg(i.op_register(n)),
            OpKind::Immediate8 | OpKind::Immediate16 | OpKind::Immediate32 | OpKind::Immediate8to16 | OpKind::Immediate8to32 => K(i.immediate(n) as u32),
            OpKind::Memory => self.load(s, i, i.memory_size().size()),
            _ => U,
        }
    }

    fn size(i: &Instruction, n: u32) -> usize {
        match i.op_kind(n) {
            OpKind::Register => i.op_register(n).size(),
            OpKind::Memory => i.memory_size().size(),
            _ => 4,
        }
    }

    fn store(&self, s: &mut State, i: &Instruction, n: u32, v: V) {
        match i.op_kind(n) {
            OpKind::Register => s.set_reg(i.op_register(n), v),
            OpKind::Memory => {
                let size = i.memory_size().size().max(1);
                match self.address(s, i) {
                    K(a) if self.img.writable(a) => s.write((GLOBAL, a as i32), size, v),
                    p => {
                        if let Some(p) = p.place() {
                            s.write(p, size, v);
                        }
                    }
                }
            }
            _ => {}
        }
    }

    /// 执行函数 `f`（起点），记下对 `watch` 里函数的调用（每处调用读 `nargs` 个参数）。
    pub fn run(&self, f: u32, watch: &HashMap<u32, usize>) -> Result<Run> {
        self.run_args(f, watch, &[])
    }

    /// 同 [`Self::run`]，栈上的参数（第一个在前）给定值。
    pub fn run_args(&self, f: u32, watch: &HashMap<u32, usize>, args: &[V]) -> Result<Run> {
        let img = self.img;
        let Some(start) = img.index(f) else {
            bail!("{}", trf!("地址 {f:08X} 不是指令起点", "address {f:08X} is not an instruction boundary"));
        };
        // 标准栈帧（`push ebp; mov ebp, esp`）里直接用 `[ebp+d]` 访问的栈变量（相对入口 esp 的偏移 d - 4）
        let slots: BTreeSet<i32> = match (img.ins.get(start), img.ins.get(start + 1)) {
            (Some(a), Some(b))
                if a.mnemonic() == Mnemonic::Push
                    && a.op0_kind() == OpKind::Register
                    && a.op0_register() == Register::EBP
                    && b.mnemonic() == Mnemonic::Mov
                    && b.op0_kind() == OpKind::Register
                    && b.op0_register() == Register::EBP
                    && b.op1_kind() == OpKind::Register
                    && b.op1_register() == Register::ESP =>
            {
                let r = img.function(f).unwrap_or(start..start);
                img.ins[r]
                    .iter()
                    .filter(|i| {
                        (0..i.op_count()).any(|n| i.op_kind(n) == OpKind::Memory) && i.memory_base() == Register::EBP && i.memory_index() == Register::None
                    })
                    .map(|i| i.memory_displacement32() as i32 - 4)
                    .collect()
            }
            _ => BTreeSet::new(),
        };
        // 循环计数：标准栈帧里 `inc / dec / add / sub [ebp+d]`，或 `mov r,[ebp+d]` 后三条内改 r 再写回 `[ebp+d]` 的栈变量
        let counters: Vec<i32> = if slots.is_empty() { Vec::new() } else { induction_slots(img, f).into_iter().collect() };
        // 汇合点上已经死了的栈变量：合并前丢掉（见 dead_slots）
        let dead = if slots.is_empty() { HashMap::new() } else { dead_slots(img, f, &self.targets) };
        let prune = |s: &mut State, k: usize| {
            if let Some(d) = dead.get(&k)
                && s.regs[EBP] == S(-4)
            {
                s.mem.retain(|&(r, o), _| r != 0 || !d.contains(&(o.div_euclid(4) * 4)));
            }
        };
        let mut entry = State::entry();
        for (n, &a) in args.iter().enumerate() {
            entry.write((0, 4 + 4 * n as i32), 4, a);
        }
        // 按循环计数器元组分桶的汇合点已见集合与待处理集合，兼顾 O(1) 定位与 STATES_PER_PC 总上限。
        type CounterKey = Vec<Option<V>>;
        #[derive(Default)]
        struct SeenAtPc {
            by_counter: HashMap<CounterKey, Vec<State>>,
            total: usize,
        }
        #[derive(Default)]
        struct PendingAtPc {
            states: Vec<State>,
            by_counter: HashMap<CounterKey, Vec<usize>>,
        }
        let counter_key = |s: &State| -> CounterKey { counters.iter().map(|&c| s.mem.get(&(0, c)).copied()).collect() };
        let mut seen: HashMap<usize, SeenAtPc> = HashMap::new();
        let mut pending: BTreeMap<usize, PendingAtPc> = BTreeMap::new();
        {
            let p = pending.entry(start).or_default();
            let key = counter_key(&entry);
            p.states.push(entry);
            p.by_counter.entry(key).or_default().push(0);
        }
        let mut out = Run::default();
        let mut steps = 0usize;
        let enqueue = |pending: &mut BTreeMap<usize, PendingAtPc>, k: usize, mut s: State| {
            prune(&mut s, k);
            let key = counter_key(&s);
            let bucket = pending.entry(k).or_default();
            if let Some(indices) = bucket.by_counter.get(&key)
                && let Some(&idx) = indices.iter().find(|&&idx| bucket.states[idx].compatible_body(&s))
            {
                bucket.states[idx] = bucket.states[idx].merge(&s);
            } else {
                let idx = bucket.states.len();
                bucket.states.push(s);
                bucket.by_counter.entry(key).or_default().push(idx);
            }
        };
        while let Some(mut entry) = pending.first_entry() {
            let k0 = *entry.key();
            let Some(mut s) = ({
                let bucket = entry.get_mut();
                let popped = bucket.states.pop();
                if let Some(ref st) = popped {
                    let key = counter_key(st);
                    if let Some(indices) = bucket.by_counter.get_mut(&key) {
                        indices.pop();
                        if indices.is_empty() {
                            bucket.by_counter.remove(&key);
                        }
                    }
                }
                popped
            }) else {
                entry.remove();
                continue;
            };
            if entry.get().states.is_empty() {
                entry.remove();
            }
            // 汇合点：和已经走过的状态合并；被已有状态包含就不用再走。
            if self.targets.contains(&img.ins[k0].ip32()) {
                prune(&mut s, k0);
                let key = counter_key(&s);
                let bucket = seen.entry(k0).or_default();
                if let Some(list) = bucket.by_counter.get_mut(&key)
                    && let Some(e) = list.iter_mut().find(|e| e.compatible_body(&s))
                {
                    let m = e.merge(&s);
                    if m == *e {
                        continue;
                    }
                    *e = m.clone();
                    s = m;
                } else if bucket.total >= STATES_PER_PC {
                    // 太多互不相容的状态（计数由未知条件控制的循环）：全部合并，不同的地方变成未知。
                    let m = bucket.by_counter.values().flatten().fold(s.clone(), |a, b| a.merge(b));
                    let m_key = counter_key(&m);
                    if bucket.by_counter.get(&m_key).is_some_and(|list| list.contains(&m)) {
                        continue;
                    }
                    bucket.by_counter.clear();
                    bucket.by_counter.insert(m_key, vec![m.clone()]);
                    bucket.total = 1;
                    s = m;
                } else {
                    bucket.by_counter.entry(key).or_default().push(s.clone());
                    bucket.total += 1;
                }
            }
            let mut k = k0;
            loop {
                steps += 1;
                if steps > STEPS {
                    bail!("{}", trf!("{:08X}：执行步数超过上限", "{:08X}: step limit exceeded", f));
                }
                let Some(i) = img.ins.get(k) else { break };
                // esp 高过入口：已经返回（不返回的调用后面接着的是别的代码），这条路到头
                if matches!(s.regs[ESP], S(o) if o > 0) {
                    break;
                }
                if k != k0 && self.targets.contains(&i.ip32()) {
                    enqueue(&mut pending, k, s);
                    break;
                }
                match self.step(&mut s, k, watch, &mut out, &slots) {
                    Next::Fall => k += 1,
                    Next::Jump(t) => {
                        if let Some(n) = img.index(t) {
                            enqueue(&mut pending, n, s);
                        }
                        break;
                    }
                    Next::Fork(t) => {
                        if let Some(n) = img.index(t) {
                            enqueue(&mut pending, n, s.clone());
                        }
                        k += 1;
                    }
                    Next::Many(ts) => {
                        for t in ts {
                            if let Some(n) = img.index(t) {
                                enqueue(&mut pending, n, s.clone());
                            }
                        }
                        break;
                    }
                    Next::States(v) => {
                        for (t, st) in v {
                            if let Some(n) = img.index(t) {
                                enqueue(&mut pending, n, st);
                            }
                        }
                        break;
                    }
                    Next::End => break,
                }
            }
        }
        Ok(out)
    }

    fn cond(s: &State, c: ConditionCode) -> Option<bool> {
        let [cf, zf, sf, of] = s.flags;
        use ConditionCode as C;
        Some(match c {
            C::o => of?,
            C::no => !of?,
            C::b => cf?,
            C::ae => !cf?,
            C::e => zf?,
            C::ne => !zf?,
            C::be => cf? || zf?,
            C::a => !cf? && !zf?,
            C::s => sf?,
            C::ns => !sf?,
            C::l => sf? != of?,
            C::ge => sf? == of?,
            C::le => zf? || sf? != of?,
            C::g => !zf? && sf? == of?,
            _ => return None,
        })
    }

    fn arith_flags(s: &mut State, a: V, b: V, r: V, size: usize, sub: bool) {
        match (a, b, r) {
            (K(a), K(b), K(r)) => {
                let m = mask(size);
                let (a, b, r) = (a & m, b & m, r & m);
                let top = 1u32 << (size * 8 - 1);
                let cf = if sub { a < b } else { r < a };
                let of = if sub { (a ^ b) & (a ^ r) & top != 0 } else { !(a ^ b) & (a ^ r) & top != 0 };
                s.flags = [Some(cf), Some(r == 0), Some(r & top != 0), Some(of)];
            }
            (S(x), S(y), _) if sub => {
                // 两个栈地址比较：只知道相等与否。
                s.flags = [None, Some(x == y), None, None];
            }
            (S(_) | T(_) | H(..), K(0), _) | (K(0), S(_) | T(_) | H(..), _) if sub => {
                // 地址和 0 比：不相等（栈、this、堆对象的地址不会是 0）。
                s.flags = [None, Some(false), None, None];
            }
            _ => s.flags = [None; 4],
        }
    }

    fn logic_flags(s: &mut State, r: V, size: usize) {
        match r {
            K(r) => {
                let m = mask(size);
                let top = 1u32 << (size * 8 - 1);
                s.flags = [Some(false), Some(r & m == 0), Some(r & top != 0), Some(false)];
            }
            _ => s.flags = [None; 4],
        }
    }

    /// SSE 搬运（movups / movq / movd …）与清零（xorps x, x），其余写 xmm 的指令让目标变成未知。
    fn sse(&self, s: &mut State, i: &Instruction) -> bool {
        let m = i.mnemonic();
        let mv = matches!(
            m,
            Mnemonic::Movups | Mnemonic::Movaps | Mnemonic::Movdqu | Mnemonic::Movdqa | Mnemonic::Movq | Mnemonic::Movd | Mnemonic::Movupd | Mnemonic::Movapd
        );
        let zero = matches!(m, Mnemonic::Xorps | Mnemonic::Pxor | Mnemonic::Xorpd);
        let x0 = if i.op_count() > 0 && i.op0_kind() == OpKind::Register { xmm_index(i.op0_register()) } else { None };
        let x1 = if i.op_count() > 1 && i.op1_kind() == OpKind::Register { xmm_index(i.op1_register()) } else { None };
        if zero && let Some(a) = x0 {
            s.xmm[a] = if x1 == Some(a) { [K(0); 4] } else { [U; 4] };
            return true;
        }
        if !mv {
            if let Some(a) = x0 {
                s.xmm[a] = [U; 4];
                return true;
            }
            return false;
        }
        match (i.op0_kind(), i.op1_kind(), x0, x1) {
            // xmm ← 内存 / 通用寄存器
            (OpKind::Register, OpKind::Memory, Some(a), _) => {
                let n = (i.memory_size().size() / 4).clamp(1, 4);
                let base = self.address(s, i);
                let mut v = [K(0); 4];
                for (d, slot) in v.iter_mut().enumerate().take(n) {
                    *slot = self.read_at(s, base.add(K(4 * d as u32)), 4, false);
                }
                s.xmm[a] = v;
            }
            (OpKind::Register, OpKind::Register, Some(a), Some(b)) => s.xmm[a] = s.xmm[b],
            (OpKind::Register, OpKind::Register, Some(a), None) => s.xmm[a] = [s.reg(i.op1_register()), K(0), K(0), K(0)],
            // 内存 / 通用寄存器 ← xmm
            (OpKind::Memory, OpKind::Register, _, Some(b)) => {
                let n = (i.memory_size().size() / 4).clamp(1, 4);
                if let Some((r, o)) = self.address(s, i).place() {
                    for d in 0..n {
                        s.write((r, o + 4 * d as i32), 4, s.xmm[b][d]);
                    }
                }
            }
            (OpKind::Register, OpKind::Register, None, Some(b)) => s.set_reg(i.op0_register(), s.xmm[b][0]),
            _ => {
                if let Some(a) = x0 {
                    s.xmm[a] = [U; 4];
                } else if i.op0_kind() == OpKind::Memory
                    && let Some(p) = self.address(s, i).place()
                {
                    s.forget(p, 16);
                }
            }
        }
        true
    }

    /// 无符号比较一个未知的寄存器和常数（`cmp r, N` 后 jb / jae / jbe / ja）：满足“小于（等于）N”的那一边，
    /// r 的取值就是 0..N（N ≤ 64），逐个列成具体值（代码自己给的界限，如 BB14 4F9350 `cmp eax,4; jb` 否则抛异常）；另一边照旧未知。
    fn guard(&self, s: &State, k: usize, target: u32) -> Option<Next> {
        use ConditionCode as C;
        let i = &self.img.ins[k];
        let c = self.img.ins.get(k.checked_sub(1)?)?;
        if c.mnemonic() != Mnemonic::Cmp || c.op0_kind() != OpKind::Register || !c.op0_register().is_gpr32() {
            return None;
        }
        if !matches!(c.op1_kind(), OpKind::Immediate8to32 | OpKind::Immediate32) || s.reg(c.op0_register()) != U {
            return None;
        }
        let n = c.immediate32();
        let next = i.next_ip32();
        // (列举的一边, 另一边, 上界是否含 N)
        let (small, other, incl) = match i.condition_code() {
            C::b => (target, next, false),
            C::be => (target, next, true),
            C::ae => (next, target, false),
            C::a => (next, target, true),
            _ => return None,
        };
        let top = if incl { n.checked_add(1)? } else { n };
        if top == 0 || top > 64 {
            return None;
        }
        let mut v = Vec::new();
        for x in 0..top {
            let mut st = s.clone();
            st.set_reg(c.op0_register(), K(x));
            st.flags = [None; 4];
            v.push((small, st));
        }
        v.push((other, s.clone()));
        Some(Next::States(v))
    }

    fn step(&self, s: &mut State, k: usize, watch: &HashMap<u32, usize>, out: &mut Run, slots: &BTreeSet<i32>) -> Next {
        let img = self.img;
        let i = &img.ins[k];
        let m = i.mnemonic();
        let size0 = if i.op_count() > 0 { Self::size(i, 0) } else { 4 };
        match i.flow_control() {
            FlowControl::Return => return Next::End,
            FlowControl::Call | FlowControl::IndirectCall => {
                let target = (i.op0_kind() == OpKind::NearBranch32).then(|| i.near_branch32());
                if let Some(t) = target
                    && let Some(&n) = watch.get(&t)
                {
                    let args: Vec<V> = (0..n as i32)
                        .map(|a| match s.regs[ESP] {
                            S(o) => s.read((0, o + 4 * a), 4),
                            _ => U,
                        })
                        .collect();
                    let mem = s.mem.clone();
                    out.calls.insert(Call { at: i.ip32(), target: t, ecx: s.regs[1], args, mem });
                }
                if let Some(t) = target
                    && self.allocators.contains(&t)
                {
                    // 新的堆对象（以分配处区分），之前同一处分配的内容作废。
                    let h = k as u32;
                    let keys: Vec<(u32, i32)> = s.mem.range((h + 1, i32::MIN)..=(h + 1, i32::MAX)).map(|(&x, _)| x).collect();
                    for x in keys {
                        s.mem.remove(&x);
                    }
                    s.regs[1] = U;
                    s.regs[2] = U;
                    s.regs[0] = H(h, 0);
                    s.flags = [None; 4];
                    // cdecl：后面的 `add esp, N` 弹参数，记的是弹完之后的位置
                    s.mark = s.regs[ESP].add(K(self.cdecl_after(k).unwrap_or(0)));
                    return Next::Fall;
                }
                let pops = match target {
                    Some(t) => self.callee_pops(t),
                    None => Pops::Unknown,
                };
                let cdecl = self.cdecl_after(k);
                // 这次调用的参数（栈上）和 this：其中的栈 / 堆地址指向的对象调用后变成未知（被调函数可能写它）。
                let sp = s.regs[ESP];
                let nargs = match (pops, cdecl, sp, s.mark) {
                    (Pops::Bytes(n), _, _, _) if n > 0 => n / 4,
                    (_, Some(n), _, _) => n / 4,
                    (Pops::Unknown, None, S(a), S(b)) if b > a => ((b - a) / 4) as u32,
                    _ => 0,
                };
                let mut passed: Vec<((u32, i32), i32)> = Vec::new();
                if let Some(p) = s.regs[1].place() {
                    let mut n = target.map_or(12, |t| self.extent(t, -1));
                    // 栈上的对象不会盖到本函数直接用的下一个栈变量
                    if p.0 == 0
                        && let Some(&next) = slots.range(p.1 + 1..).next()
                    {
                        n = n.min(next - p.1);
                    }
                    // 落在本函数一个 4 字节栈变量中间的对象是空类（工厂之类的哑对象，BB08 `lea ecx,[ebp+0Fh]` 而 [ebp+0Ch] 是计数），被调函数不会写它
                    if p.0 == 0
                        && let Some(&below) = slots.range(..p.1).next_back()
                        && below + 4 > p.1
                    {
                        n = 0;
                    }
                    passed.push((p, n));
                }
                if let S(o) = sp {
                    for a in 0..nargs.min(16) as i32 {
                        if let Some(p) = s.read((0, o + 4 * a), 4).place() {
                            passed.push((p, target.map_or(12, |t| self.extent(t, a))));
                        }
                    }
                }
                match pops {
                    Pops::Never => return Next::End,
                    Pops::Bytes(n) => s.regs[ESP] = s.regs[ESP].add(K(n)),
                    Pops::Unknown if cdecl.is_some() => {}
                    Pops::Unknown => s.regs[ESP] = s.mark,
                }
                for r in [0, 1, 2] {
                    s.regs[r] = U;
                }
                s.flags = [None; 4];
                for (p, n) in passed {
                    s.forget(p, n);
                }
                s.mark = s.regs[ESP].add(K(cdecl.unwrap_or(0)));
                return Next::Fall;
            }
            FlowControl::UnconditionalBranch => {
                return if i.op0_kind() == OpKind::NearBranch32 { Next::Jump(i.near_branch32()) } else { Next::End };
            }
            FlowControl::ConditionalBranch => {
                if i.op0_kind() != OpKind::NearBranch32 {
                    return Next::End;
                }
                let t = i.near_branch32();
                if matches!(m, Mnemonic::Jecxz | Mnemonic::Loop | Mnemonic::Loope | Mnemonic::Loopne) {
                    return Next::Fork(t);
                }
                return match Self::cond(s, i.condition_code()) {
                    Some(true) => Next::Jump(t),
                    Some(false) => Next::Fall,
                    None => self.guard(s, k, t).unwrap_or(Next::Fork(t)),
                };
            }
            FlowControl::IndirectBranch => {
                // 跳转表 `jmp [r*4+表]`
                if i.op0_kind() == OpKind::Memory && i.memory_index_scale() == 4 && i.memory_base() == Register::None {
                    let t = i.memory_displacement32();
                    return match s.reg(i.memory_index()) {
                        K(x) => img.u32(t.wrapping_add(x * 4)).map_or(Next::End, Next::Jump),
                        _ => {
                            // 前面的 `cmp r, N` + `ja`：0..=N
                            let r = i.memory_index().full_register32();
                            let n = (k.saturating_sub(4)..k).rev().find_map(|j| {
                                let c = &img.ins[j];
                                (c.mnemonic() == Mnemonic::Cmp
                                    && c.op0_kind() == OpKind::Register
                                    && c.op0_register().full_register32() == r
                                    && matches!(c.op1_kind(), OpKind::Immediate8to32 | OpKind::Immediate32))
                                .then(|| c.immediate32())
                            });
                            match n {
                                Some(n) if n < 256 => Next::Many((0..=n).filter_map(|x| img.u32(t + x * 4)).collect()),
                                _ => Next::End,
                            }
                        }
                    };
                }
                return Next::End;
            }
            FlowControl::Interrupt | FlowControl::Exception => return Next::End,
            _ => {}
        }
        if self.sse(s, i) {
            return Next::Fall;
        }
        match m {
            Mnemonic::Nop | Mnemonic::Int3 => {}
            Mnemonic::Mov => {
                let v = self.operand(s, i, 1);
                if i.op0_kind() == OpKind::Memory
                    && self.address(s, i) == T(0)
                    && let K(vt) = v
                    && img.vtable_class(vt).is_some()
                {
                    out.this_vtables.insert((i.ip32(), vt));
                }
                self.store(s, i, 0, v);
            }
            Mnemonic::Movzx => {
                let v = self.operand(s, i, 1);
                self.store(s, i, 0, v);
            }
            Mnemonic::Movsx => {
                let n = Self::size(i, 1);
                let v = match self.operand(s, i, 1) {
                    K(x) if n == 1 => K(x as u8 as i8 as i32 as u32),
                    K(x) if n == 2 => K(x as u16 as i16 as i32 as u32),
                    v => v,
                };
                self.store(s, i, 0, v);
            }
            Mnemonic::Lea => {
                let v = self.address(s, i);
                s.set_reg(i.op0_register(), v);
            }
            Mnemonic::Add | Mnemonic::Sub | Mnemonic::Cmp => {
                let a = self.operand(s, i, 0);
                let b = self.operand(s, i, 1);
                let sub = m != Mnemonic::Add;
                let r = if sub { a.sub(b) } else { a.add(b) };
                let r = match r {
                    K(x) => K(x & mask(size0)),
                    v if size0 == 4 => v,
                    _ => U,
                };
                Self::arith_flags(s, a, b, r, size0, sub);
                if m != Mnemonic::Cmp {
                    self.store(s, i, 0, r);
                }
            }
            Mnemonic::Adc | Mnemonic::Sbb => {
                let a = self.operand(s, i, 0);
                let b = self.operand(s, i, 1);
                let r = match (a, b, s.flags[0]) {
                    (K(x), K(y), Some(c)) => {
                        let c = u32::from(c);
                        K(if m == Mnemonic::Adc { x.wrapping_add(y).wrapping_add(c) } else { x.wrapping_sub(y).wrapping_sub(c) } & mask(size0))
                    }
                    // sbb r, r = -CF（a 是什么都一样）
                    (_, _, Some(c))
                        if m == Mnemonic::Sbb
                            && i.op0_kind() == OpKind::Register
                            && i.op1_kind() == OpKind::Register
                            && i.op0_register() == i.op1_register() =>
                    {
                        K(if c { mask(size0) } else { 0 })
                    }
                    _ => U,
                };
                s.flags = [None; 4];
                self.store(s, i, 0, r);
            }
            Mnemonic::Inc | Mnemonic::Dec => {
                let a = self.operand(s, i, 0);
                let r = if m == Mnemonic::Inc { a.add(K(1)) } else { a.sub(K(1)) };
                let r = match r {
                    K(x) => K(x & mask(size0)),
                    v if size0 == 4 => v,
                    _ => U,
                };
                let cf = s.flags[0];
                Self::arith_flags(s, a, K(1), r, size0, m == Mnemonic::Dec);
                s.flags[0] = cf;
                self.store(s, i, 0, r);
            }
            Mnemonic::Neg => {
                let a = self.operand(s, i, 0);
                let r = K(0).sub(a);
                Self::arith_flags(s, K(0), a, r, size0, true);
                self.store(s, i, 0, r);
            }
            Mnemonic::Not => {
                let r = match self.operand(s, i, 0) {
                    K(x) => K(!x & mask(size0)),
                    _ => U,
                };
                self.store(s, i, 0, r);
            }
            Mnemonic::And | Mnemonic::Or | Mnemonic::Xor | Mnemonic::Test => {
                let same = i.op0_kind() == OpKind::Register && i.op1_kind() == OpKind::Register && i.op0_register() == i.op1_register();
                let a = self.operand(s, i, 0);
                let b = self.operand(s, i, 1);
                let r = match (m, a, b) {
                    (Mnemonic::Xor, _, _) if same => K(0),
                    (Mnemonic::And | Mnemonic::Test, K(0), _) | (Mnemonic::And | Mnemonic::Test, _, K(0)) => K(0),
                    (Mnemonic::Or, K(x), _) | (Mnemonic::Or, _, K(x)) if x & mask(size0) == mask(size0) => K(mask(size0)),
                    (Mnemonic::And | Mnemonic::Test, K(x), K(y)) => K(x & y),
                    (Mnemonic::Or, K(x), K(y)) => K(x | y),
                    (Mnemonic::Xor, K(x), K(y)) => K(x ^ y),
                    // 地址与自身相与 / 测试：非空（栈、this、堆对象的地址不会是 0）
                    (Mnemonic::Test, a, b) if same && matches!(a, S(_) | T(_) | H(..)) && a == b => K(1),
                    _ => U,
                };
                Self::logic_flags(s, r, size0);
                if m != Mnemonic::Test {
                    self.store(s, i, 0, r);
                }
            }
            Mnemonic::Imul if i.op_count() >= 2 => {
                let (a, b) = if i.op_count() == 3 { (self.operand(s, i, 1), self.operand(s, i, 2)) } else { (self.operand(s, i, 0), self.operand(s, i, 1)) };
                let r = match (a, b) {
                    (K(x), K(y)) => K(x.wrapping_mul(y)),
                    _ => U,
                };
                s.flags = [None; 4];
                self.store(s, i, 0, r);
            }
            Mnemonic::Shl | Mnemonic::Shr | Mnemonic::Sar => {
                let a = self.operand(s, i, 0);
                let n = self.operand(s, i, 1);
                let r = match (a, n) {
                    (K(x), K(n)) => {
                        let n = n & 31;
                        K(match m {
                            Mnemonic::Shl => x << n,
                            Mnemonic::Shr => (x & mask(size0)) >> n,
                            _ => ((x as i32) >> n) as u32,
                        } & mask(size0))
                    }
                    _ => U,
                };
                Self::logic_flags(s, r, size0);
                s.flags[0] = None;
                self.store(s, i, 0, r);
            }
            Mnemonic::Push => {
                let v = self.operand(s, i, 0);
                s.push(v);
            }
            Mnemonic::Pop => {
                let v = s.pop();
                self.store(s, i, 0, v);
            }
            Mnemonic::Leave => {
                s.regs[ESP] = s.regs[EBP];
                let v = s.pop();
                s.regs[EBP] = v;
            }
            Mnemonic::Cdq => {
                s.regs[2] = match s.regs[0] {
                    K(x) => K(if (x as i32) < 0 { u32::MAX } else { 0 }),
                    _ => U,
                };
            }
            Mnemonic::Xchg => {
                let a = self.operand(s, i, 0);
                let b = self.operand(s, i, 1);
                self.store(s, i, 0, b);
                self.store(s, i, 1, a);
            }
            // rep movsd：ecx 个 dword 从 [esi] 搬到 [edi]
            Mnemonic::Movsd if i.has_rep_prefix() && i.op_count() == 2 && i.op0_kind() != OpKind::Register => {
                if let (K(n), src, Some((r, o))) = (s.regs[1], s.regs[6], s.regs[7].place())
                    && n <= 64
                {
                    for d in 0..n {
                        let v = self.read_at(s, src.add(K(4 * d)), 4, false);
                        s.write((r, o + 4 * d as i32), 4, v);
                    }
                } else if let Some(p) = s.regs[7].place() {
                    s.forget(p, 256);
                }
                s.regs[1] = K(0);
                s.regs[6] = U;
                s.regs[7] = U;
            }
            Mnemonic::Seta
            | Mnemonic::Setae
            | Mnemonic::Setb
            | Mnemonic::Setbe
            | Mnemonic::Sete
            | Mnemonic::Setg
            | Mnemonic::Setge
            | Mnemonic::Setl
            | Mnemonic::Setle
            | Mnemonic::Setne
            | Mnemonic::Setno
            | Mnemonic::Setnp
            | Mnemonic::Setns
            | Mnemonic::Seto
            | Mnemonic::Setp
            | Mnemonic::Sets => {
                let v = Self::cond(s, i.condition_code()).map_or(U, |c| K(u32::from(c)));
                self.store(s, i, 0, v);
            }
            Mnemonic::Cmova
            | Mnemonic::Cmovae
            | Mnemonic::Cmovb
            | Mnemonic::Cmovbe
            | Mnemonic::Cmove
            | Mnemonic::Cmovg
            | Mnemonic::Cmovge
            | Mnemonic::Cmovl
            | Mnemonic::Cmovle
            | Mnemonic::Cmovne
            | Mnemonic::Cmovno
            | Mnemonic::Cmovnp
            | Mnemonic::Cmovns
            | Mnemonic::Cmovo
            | Mnemonic::Cmovp
            | Mnemonic::Cmovs => {
                let v = match Self::cond(s, i.condition_code()) {
                    Some(true) => self.operand(s, i, 1),
                    Some(false) => self.operand(s, i, 0),
                    None => U,
                };
                self.store(s, i, 0, v);
            }
            _ => {
                // 不认识的指令：它写的东西变成未知。
                if i.op_count() > 0 {
                    match i.op0_kind() {
                        OpKind::Register => s.set_reg(i.op0_register(), U),
                        OpKind::Memory => {
                            if let Some(p) = self.address(s, i).place() {
                                s.forget(p, i.memory_size().size().max(4) as i32);
                            }
                        }
                        _ => {}
                    }
                }
                if matches!(m, Mnemonic::Mul | Mnemonic::Imul | Mnemonic::Div | Mnemonic::Idiv) {
                    s.regs[0] = U;
                    s.regs[2] = U;
                }
                if matches!(m, Mnemonic::Stosd | Mnemonic::Stosb | Mnemonic::Movsd | Mnemonic::Movsb | Mnemonic::Stosw | Mnemonic::Movsw) {
                    if let Some(p) = s.regs[7].place() {
                        s.forget(p, 256);
                    }
                    s.regs[1] = U;
                    s.regs[6] = U;
                    s.regs[7] = U;
                }
                s.flags = [None; 4];
            }
        }
        Next::Fall
    }
}

enum Next {
    Fall,
    Jump(u32),
    Fork(u32),
    Many(Vec<u32>),
    /// 几个后继状态（地址, 状态）
    States(Vec<(u32, State)>),
    End,
}

/// 执行一个函数的结果。
#[derive(Debug, Default)]
pub struct Run {
    /// 对关注的函数的调用（参数的组合各记一次）。
    pub calls: BTreeSet<Call>,
    /// 写进 `[this]` 的虚表：(指令地址, 虚表)。
    pub this_vtables: BTreeSet<(u32, u32)>,
}

/// 标准栈帧函数里当循环计数用的栈变量（相对入口 esp 的偏移）。
fn induction_slots(img: &Image, f: u32) -> BTreeSet<i32> {
    let Some(r) = img.function(f) else { return BTreeSet::new() };
    let ins = &img.ins[r];
    let slot = |i: &Instruction, n: u32| -> Option<i32> {
        (i.op_kind(n) == OpKind::Memory && i.memory_base() == Register::EBP && i.memory_index() == Register::None).then(|| i.memory_displacement32() as i32 - 4)
    };
    let mut out = BTreeSet::new();
    for (k, i) in ins.iter().enumerate() {
        let m = i.mnemonic();
        if (matches!(m, Mnemonic::Inc | Mnemonic::Dec) || (matches!(m, Mnemonic::Add | Mnemonic::Sub) && i.op1_kind() != OpKind::Register))
            && let Some(s) = slot(i, 0)
        {
            out.insert(s);
        }
        if m == Mnemonic::Mov
            && i.op0_kind() == OpKind::Register
            && let Some(s) = slot(i, 1)
        {
            let r = i.op0_register().full_register32();
            let window = &ins[k + 1..(k + 4).min(ins.len())];
            let bumped = window.iter().any(|n| {
                matches!(n.mnemonic(), Mnemonic::Inc | Mnemonic::Dec | Mnemonic::Add | Mnemonic::Sub)
                    && n.op0_kind() == OpKind::Register
                    && n.op0_register().full_register32() == r
            });
            let back = window
                .iter()
                .any(|n| n.mnemonic() == Mnemonic::Mov && slot(n, 0) == Some(s) && n.op1_kind() == OpKind::Register && n.op1_register().full_register32() == r);
            if bumped && back {
                out.insert(s);
            }
        }
    }
    out
}

/// 标准栈帧函数里每个汇合点（跳转目标）上已经死了的栈变量（相对入口 esp 的偏移，按 4 字节一格）：从这里往后的任何路径上，
/// 读它之前都先整格写过、或者根本不再读。合并状态前把这些格子丢掉，前面循环留下、之后不再用的值就不会让状态越积越多
/// （例如 CharaSelect00Dialog01 `0x4DCEB0`：前一个循环每圈改写的 `[ebp-28h]` 让循环头 `0x4DDAB8` 的状态超过上限、循环计数被合并成未知）。
///
/// 后向数据流（活跃性）：读 = 任何访问 `[ebp+d]` 的指令，除了整格的 `mov [ebp+d], …`（写，杀掉这一格）；
/// 取过地址的（`lea r,[ebp+d]`，到本函数直接访问的下一个栈变量为止）、本函数从不直接读的（只写，经指针读）当作一直活着；
/// 间接跳转之后、跳出本函数的都当作全部活着 / 不再读；`ret` 之后都不再读。
fn dead_slots(img: &Image, f: u32, targets: &HashSet<u32>) -> HashMap<usize, BTreeSet<i32>> {
    let Some(r) = img.function(f) else { return HashMap::new() };
    let ins = &img.ins[r.clone()];
    let ebp_mem =
        |i: &Instruction| (0..i.op_count()).any(|n| i.op_kind(n) == OpKind::Memory) && i.memory_base() == Register::EBP && i.memory_index() == Register::None;
    let gran = |d: i32| (d - 4).div_euclid(4) * 4;
    // 局部变量的格子（d < 0）
    let disps: BTreeSet<i32> = ins.iter().filter(|i| ebp_mem(i)).map(|i| i.memory_displacement32() as i32).filter(|&d| d < 0).collect();
    let grans: Vec<i32> = {
        let mut g: BTreeSet<i32> = BTreeSet::new();
        for &d in &disps {
            g.insert(gran(d));
        }
        // 多字节访问跨到的格子
        for i in ins.iter().filter(|i| ebp_mem(i) && (i.memory_displacement32() as i32) < 0) {
            let d = i.memory_displacement32() as i32;
            let n = (i.memory_size().size() as i32).max(1);
            let mut o = gran(d);
            while o < d - 4 + n {
                g.insert(o);
                o += 4;
            }
        }
        g.into_iter().filter(|&o| o < -4).collect()
    };
    let n = grans.len();
    if n == 0 {
        return HashMap::new();
    }
    let idx = |o: i32| grans.binary_search(&o).ok();
    let words = n.div_ceil(64);
    let set = |b: &mut [u64], k: usize| b[k / 64] |= 1 << (k % 64);
    // 取过地址的格子
    let mut taken = vec![0u64; words];
    for i in ins.iter().filter(|i| i.mnemonic() == Mnemonic::Lea && ebp_mem(i)) {
        let d = i.memory_displacement32() as i32;
        let end = disps.range(d + 1..).next().copied().unwrap_or(0);
        let mut o = gran(d);
        while o < end - 4 {
            if let Some(k) = idx(o) {
                set(&mut taken, k);
            }
            o += 4;
        }
    }
    let all = {
        let mut b = vec![0u64; words];
        for k in 0..n {
            set(&mut b, k);
        }
        b
    };
    // 每条的 gen / kill（平铺连续内存块，避免 len 次独立 Vec 分配）
    let len = ins.len();
    let mut gen_ = vec![0u64; len * words];
    let mut kill = vec![0u64; len * words];
    let mut any_gen = vec![0u64; words];
    for (j, i) in ins.iter().enumerate() {
        if !ebp_mem(i) || i.mnemonic() == Mnemonic::Lea {
            continue;
        }
        let d = i.memory_displacement32() as i32;
        if d >= 0 {
            continue;
        }
        let size = (i.memory_size().size() as i32).max(1);
        // 搬运指令写内存（mov、movups、movq……）不算读
        let write = i.op0_kind() == OpKind::Memory
            && matches!(
                i.mnemonic(),
                Mnemonic::Mov
                    | Mnemonic::Movups
                    | Mnemonic::Movaps
                    | Mnemonic::Movq
                    | Mnemonic::Movd
                    | Mnemonic::Movdqu
                    | Mnemonic::Movdqa
                    | Mnemonic::Movss
                    | Mnemonic::Movsd
            );
        let row = j * words;
        if write {
            if size == 4
                && (d - 4) % 4 == 0
                && let Some(k) = idx(d - 4)
            {
                set(&mut kill[row..row + words], k);
            }
            continue;
        }
        let mut o = gran(d);
        while o < d - 4 + size {
            if let Some(k) = idx(o) {
                set(&mut gen_[row..row + words], k);
                set(&mut any_gen, k);
            }
            o += 4;
        }
    }
    // 本函数里从不直接读的格子（只写，比如运行时拼的描述符的字段）是经指针读的：一直活着
    for k in 0..n {
        if any_gen[k / 64] & (1 << (k % 64)) == 0 {
            set(&mut taken, k);
        }
    }
    // 后继
    let at = |ip: u32| img.index(ip).filter(|k| r.contains(k)).map(|k| k - r.start);
    let succ: Vec<(Vec<usize>, bool)> = ins
        .iter()
        .enumerate()
        .map(|(j, i)| match i.flow_control() {
            FlowControl::Return => (Vec::new(), false),
            // switch 的跳转表 `jmp [r*4+表]`：表里连续指向本函数的项都是后继；认不出的间接跳转当作全部活着
            FlowControl::IndirectBranch if i.op0_kind() == OpKind::Memory && i.memory_index_scale() == 4 && i.memory_base() == Register::None => {
                let t = i.memory_displacement32();
                let mut v = Vec::new();
                while let Some(k) = img.u32(t + 4 * v.len() as u32).and_then(at) {
                    v.push(k);
                }
                let unknown = v.is_empty();
                (v, unknown)
            }
            FlowControl::IndirectBranch => (Vec::new(), true),
            FlowControl::UnconditionalBranch => (at(i.near_branch32()).into_iter().collect(), false),
            FlowControl::ConditionalBranch => (at(i.near_branch32()).into_iter().chain((j + 1 < len).then_some(j + 1)).collect(), false),
            _ => ((j + 1 < len).then_some(j + 1).into_iter().collect(), false),
        })
        .collect();
    let mut live_in = vec![0u64; len * words];
    let mut out = vec![0u64; words];
    let mut v = vec![0u64; words];
    let mut changed = true;
    while changed {
        changed = false;
        for j in (0..len).rev() {
            if succ[j].1 {
                out.copy_from_slice(&all);
            } else {
                out.fill(0);
            }
            for &s in &succ[j].0 {
                let s_row = s * words;
                for w in 0..words {
                    out[w] |= live_in[s_row + w];
                }
            }
            let row = j * words;
            for w in 0..words {
                v[w] = gen_[row + w] | (out[w] & !kill[row + w]) | taken[w];
            }
            if v.as_slice() != &live_in[row..row + words] {
                live_in[row..row + words].copy_from_slice(&v);
                changed = true;
            }
        }
    }
    let mut res = HashMap::new();
    for (j, i) in ins.iter().enumerate() {
        if !targets.contains(&i.ip32()) {
            continue;
        }
        let row = j * words;
        let dead: BTreeSet<i32> = (0..n).filter(|&k| live_in[row + k / 64] & (1 << (k % 64)) == 0).map(|k| grans[k]).collect();
        if !dead.is_empty() {
            res.insert(r.start + j, dead);
        }
    }
    res
}
