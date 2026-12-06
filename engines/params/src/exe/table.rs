//! 代码怎么下标一张静态表：`表 + i*步长`，以及 i 的上限（循环 / 越界检查的 `cmp i, N`）。
//!
//! 从引用表地址的那条指令往回取一段直线代码（遇到跳转目标就从它开始，遇到跳转 / 返回就从它后面开始，最多 [`WINDOW`] 条），
//! 顺着算每个寄存器的线性式（常数 + Σ 系数 × 原子）。原子是栈上的局部变量 `[ebp+d]`，或这段代码开始前、
//! 或某条不认识的指令（调用、读内存……）定下的寄存器值。认得的只有：`mov`、`lea`、`add`、`sub`、`imul`、`shl`、`xor r,r`。
//!
//! 上限：同一函数里对这个原子的 `cmp 原子, 立即数`（后面紧跟条件跳转），立即数不是 0（和 0 比是下限）。局部变量取
//! 引用之前最近的一条，没有再取之后最近的一条；寄存器原子只认引用之前、中间没有改写这个寄存器的那条。都没有就是“没有上限”。
//!
//! 这是给 [`super::kinds`] 用的定位手段：每种表在哪个函数里、步长多少、有几维，那边按引擎的代码写死并核对。

use std::collections::HashSet;

use iced_x86::{FlowControl, Instruction, Mnemonic, OpKind, Register};

use super::image::Image;

/// 往回最多看多少条指令。
const WINDOW: usize = 16;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Atom {
    /// `[ebp + d]`
    Slot(i64),
    /// 寄存器在指令下标处的值（这段开头的值，或不认识的指令写进去的值）。
    Reg(Register, usize),
}

#[derive(Clone, Debug, Default, PartialEq)]
struct Linear {
    konst: i64,
    terms: Vec<(Atom, i64)>,
}

impl Linear {
    fn atom(a: Atom) -> Self {
        Linear { konst: 0, terms: vec![(a, 1)] }
    }
    fn konst(k: i64) -> Self {
        Linear { konst: k, terms: Vec::new() }
    }
    fn add(mut self, o: &Linear, sign: i64) -> Self {
        self.konst += sign * o.konst;
        for &(a, c) in &o.terms {
            match self.terms.iter_mut().find(|(b, _)| *b == a) {
                Some(t) => t.1 += sign * c,
                None => self.terms.push((a, sign * c)),
            }
        }
        self.terms.retain(|&(_, c)| c != 0);
        self
    }
    fn scale(mut self, k: i64) -> Self {
        self.konst *= k;
        for t in &mut self.terms {
            t.1 *= k;
        }
        self.terms.retain(|&(_, c)| c != 0);
        self
    }
}

/// 一处下标表的写法：表的地址、每一维的步长和上限（没有上限的维是 None）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Indexed {
    /// 引用表地址的指令。
    pub at: u32,
    pub base: u32,
    /// (步长, 上限)，步长从大到小。
    pub dims: Vec<(u32, Option<u32>)>,
}

/// 全部跳转目标（条件、无条件跳转；不含 call）。
pub fn branch_targets(img: &Image) -> HashSet<u32> {
    img.ins
        .iter()
        .filter(|i| matches!(i.flow_control(), FlowControl::ConditionalBranch | FlowControl::UnconditionalBranch) && i.op0_kind() == OpKind::NearBranch32)
        .map(|i| i.near_branch32())
        .collect()
}

fn full(r: Register) -> Register {
    r.full_register32()
}

/// 函数 `f` 里的第 `k` 条指令引用了数据地址 `base`：按上面的办法算出下标写法。式子里没有原子（不是下标访问）返回 None。
pub fn resolve(img: &Image, targets: &HashSet<u32>, f: &std::ops::Range<usize>, k: usize, base: u32) -> Option<Indexed> {
    resolve_with(img, targets, f, k, base, false)
}

/// 同 [`resolve`]，`compare` 时引用表的那条也可以是 `cmp` / `test`（只读字段做比较，比如组表的个数字段）。
pub fn resolve_with(img: &Image, targets: &HashSet<u32>, f: &std::ops::Range<usize>, k: usize, base: u32, compare: bool) -> Option<Indexed> {
    // 段的开头。
    let mut s = k;
    while s > f.start && k - s < WINDOW {
        let prev = &img.ins[s - 1];
        if targets.contains(&img.ins[s].ip32())
            || matches!(
                prev.flow_control(),
                FlowControl::ConditionalBranch | FlowControl::UnconditionalBranch | FlowControl::Return | FlowControl::IndirectBranch
            )
        {
            break;
        }
        s -= 1;
    }
    let mut regs: Vec<(Register, Linear)> = Vec::new();
    let get = |regs: &Vec<(Register, Linear)>, r: Register, at: usize| -> Linear {
        regs.iter().find(|(x, _)| *x == full(r)).map(|(_, l)| l.clone()).unwrap_or_else(|| Linear::atom(Atom::Reg(full(r), at)))
    };
    let set = |regs: &mut Vec<(Register, Linear)>, r: Register, l: Linear| {
        regs.retain(|(x, _)| *x != full(r));
        regs.push((full(r), l));
    };
    let address = |regs: &Vec<(Register, Linear)>, i: &Instruction, at: usize| -> Option<Linear> {
        let mut l = Linear::konst(i64::from(i.memory_displacement32() as i32));
        if i.memory_base() == Register::EBP && i.memory_index() == Register::None {
            return None;
        }
        if i.memory_base() != Register::None {
            l = l.add(&get(regs, i.memory_base(), at), 1);
        }
        if i.memory_index() != Register::None {
            l = l.add(&get(regs, i.memory_index(), at).scale(i64::from(i.memory_index_scale())), 1);
        }
        Some(l)
    };
    let mut result: Option<Linear> = None;
    for j in s..=k {
        let i = &img.ins[j];
        let r0 = i.op0_register();
        let value = |n: u32, regs: &Vec<(Register, Linear)>| -> Option<Linear> {
            match i.op_kind(n) {
                OpKind::Register => Some(get(regs, i.op_register(n), s)),
                OpKind::Immediate32 | OpKind::Immediate8to32 | OpKind::Immediate8 => Some(Linear::konst(i64::from(i.immediate32() as i32))),
                _ => None,
            }
        };
        // 引用表的那条：算出地址式就结束。
        if j == k {
            result = match (i.mnemonic(), i.op0_kind()) {
                (Mnemonic::Lea, _) | (Mnemonic::Mov | Mnemonic::Push | Mnemonic::Movzx | Mnemonic::Movsx, _) | (Mnemonic::Cmp | Mnemonic::Test, _)
                    if (compare || !matches!(i.mnemonic(), Mnemonic::Cmp | Mnemonic::Test))
                        && i.memory_displacement32() == base
                        && (0..i.op_count()).any(|n| i.op_kind(n) == OpKind::Memory) =>
                {
                    address(&regs, i, s)
                }
                (Mnemonic::Add, OpKind::Register) if i.op1_kind() == OpKind::Immediate32 && i.immediate32() == base => {
                    Some(get(&regs, r0, s).add(&Linear::konst(i64::from(base)), 1))
                }
                _ => None,
            };
            break;
        }
        let w = i.op0_kind() == OpKind::Register && r0.is_gpr32();
        let next = match i.mnemonic() {
            Mnemonic::Mov if w => match i.op1_kind() {
                OpKind::Memory if i.memory_base() == Register::EBP && i.memory_index() == Register::None => {
                    Some(Linear::atom(Atom::Slot(i64::from(i.memory_displacement32() as i32))))
                }
                _ => value(1, &regs),
            },
            Mnemonic::Lea if w => address(&regs, i, s),
            Mnemonic::Add if w => value(1, &regs).map(|v| get(&regs, r0, s).add(&v, 1)),
            Mnemonic::Sub if w => value(1, &regs).map(|v| get(&regs, r0, s).add(&v, -1)),
            Mnemonic::Shl if w && i.op1_kind() == OpKind::Immediate8 && i.immediate8() < 32 => Some(get(&regs, r0, s).scale(1 << i.immediate8())),
            Mnemonic::Imul if w && i.op_count() == 3 && i.op1_kind() == OpKind::Register => {
                Some(get(&regs, i.op1_register(), s).scale(i64::from(i.immediate32() as i32)))
            }
            Mnemonic::Imul if w && i.op_count() == 2 => match (get(&regs, r0, s), value(1, &regs)) {
                (a, Some(b)) if b.terms.is_empty() => Some(a.scale(b.konst)),
                (a, Some(b)) if a.terms.is_empty() => Some(b.scale(a.konst)),
                _ => None,
            },
            Mnemonic::Xor if w && i.op1_kind() == OpKind::Register && i.op1_register() == r0 => Some(Linear::konst(0)),
            _ => None,
        };
        match next {
            Some(l) => set(&mut regs, r0, l),
            None => {
                // 不认识的指令：它写的寄存器从这里起是新的原子；调用写 eax、ecx、edx。
                let mut written: Vec<Register> = Vec::new();
                if w {
                    written.push(r0);
                }
                if i.flow_control() == FlowControl::Call || i.flow_control() == FlowControl::IndirectCall {
                    written.extend([Register::EAX, Register::ECX, Register::EDX]);
                }
                if matches!(i.mnemonic(), Mnemonic::Imul | Mnemonic::Mul | Mnemonic::Idiv | Mnemonic::Div | Mnemonic::Cdq) && i.op_count() <= 1 {
                    written.extend([Register::EAX, Register::EDX]);
                }
                for r in written {
                    set(&mut regs, r, Linear::atom(Atom::Reg(full(r), j + 1)));
                }
            }
        }
    }
    let l = result?;
    if l.konst != i64::from(base) || l.terms.is_empty() || l.terms.iter().any(|&(_, c)| c <= 0 || c > 0x10000) {
        return None;
    }
    let mut dims: Vec<(u32, Option<u32>)> = l.terms.iter().map(|&(a, c)| (c as u32, bound(img, f, s, k, a))).collect();
    dims.sort_by_key(|a| std::cmp::Reverse(a.0));
    Some(Indexed { at: img.ins[k].ip32(), base, dims })
}

/// `cmp 原子, N` 后面紧跟条件跳转：N（不是 0）。
fn compares(img: &Image, j: usize, a: Atom) -> Option<u32> {
    let i = &img.ins[j];
    if i.mnemonic() != Mnemonic::Cmp || !matches!(i.op1_kind(), OpKind::Immediate32 | OpKind::Immediate8to32) {
        return None;
    }
    let hit = match a {
        Atom::Slot(d) => {
            let slot =
                |x: &Instruction| x.memory_base() == Register::EBP && x.memory_index() == Register::None && i64::from(x.memory_displacement32() as i32) == d;
            (i.op0_kind() == OpKind::Memory && slot(i))
                // 循环头 `mov [ebp+d], r; cmp r, N`：比较的是刚存进局部变量的同一个寄存器（TINTIN CSoundBtn 51C6CA）
                || (i.op0_kind() == OpKind::Register
                    && j > 0
                    && img.ins[j - 1].mnemonic() == Mnemonic::Mov
                    && img.ins[j - 1].op0_kind() == OpKind::Memory
                    && slot(&img.ins[j - 1])
                    && img.ins[j - 1].op1_kind() == OpKind::Register
                    && full(img.ins[j - 1].op1_register()) == full(i.op0_register()))
        }
        Atom::Reg(r, _) => i.op0_kind() == OpKind::Register && full(i.op0_register()) == r,
    };
    let jcc = img.ins.get(j + 1).is_some_and(|n| n.flow_control() == FlowControl::ConditionalBranch);
    let n = i.immediate32();
    (hit && jcc && n != 0).then_some(n)
}

fn writes(i: &Instruction, r: Register) -> bool {
    (i.op0_kind() == OpKind::Register && full(i.op0_register()) == r)
        || (matches!(i.flow_control(), FlowControl::Call | FlowControl::IndirectCall) && matches!(r, Register::EAX | Register::ECX | Register::EDX))
}

fn bound(img: &Image, f: &std::ops::Range<usize>, s: usize, k: usize, a: Atom) -> Option<u32> {
    match a {
        Atom::Slot(_) => {
            // 循环条件（比较后的条件跳转往回跳）优先：循环体里别的比较（BB13 4ED291 `cmp [ebp-34h],3; jge` 是体内的分支，
            // 循环条件是 4ED82B `cmp eax,4; jb 4ECCA4`）不是上限
            let back =
                |j: usize| img.ins.get(j + 1).is_some_and(|n| n.flow_control() == FlowControl::ConditionalBranch && n.near_branch32() < img.ins[j].ip32());
            let loops: Vec<u32> =
                (f.start..f.end).filter(|&j| back(j)).filter_map(|j| compares(img, j, a)).collect::<std::collections::BTreeSet<u32>>().into_iter().collect();
            match loops.as_slice() {
                [n] => Some(*n),
                _ => (f.start..k).rev().find_map(|j| compares(img, j, a)).or_else(|| (k + 1..f.end).find_map(|j| compares(img, j, a))),
            }
        }
        Atom::Reg(r, def) => {
            // 原子在 def 处定下：def 之后（到引用）中间不能改写；def 是段开头时往前找，直到改写它的指令为止。
            let from = if def == s { f.start } else { def };
            for j in (from..k).rev() {
                if let Some(n) = compares(img, j, a) {
                    return Some(n);
                }
                if j < def && writes(&img.ins[j], r) {
                    return None;
                }
            }
            None
        }
    }
}
