//! 寄存器的活跃范围。

use super::*;

/// 寄存器的集合：第 0 位是标志。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct Set(pub(super) Vec<u64>);

impl Set {
    pub(super) fn add(&mut self, n: usize) {
        if self.0.len() <= n / 64 {
            self.0.resize(n / 64 + 1, 0);
        }
        if let Some(w) = self.0.get_mut(n / 64) {
            *w |= 1 << (n % 64);
        }
    }

    pub(super) fn remove(&mut self, n: usize) {
        if let Some(w) = self.0.get_mut(n / 64) {
            *w &= !(1 << (n % 64));
        }
    }

    pub(super) fn has(&self, n: usize) -> bool {
        self.0.get(n / 64).is_some_and(|w| w >> (n % 64) & 1 == 1)
    }

    pub(super) fn join(&mut self, o: &Set) {
        if self.0.len() < o.0.len() {
            self.0.resize(o.0.len(), 0);
        }
        self.0.iter_mut().zip(&o.0).for_each(|(a, b)| *a |= b);
    }

    pub(super) fn same(&self, o: &Set) -> bool {
        (0..self.0.len().max(o.0.len())).all(|k| self.0.get(k).unwrap_or(&0) == o.0.get(k).unwrap_or(&0))
    }

    #[inline]
    pub(super) fn is_empty(&self) -> bool {
        self.0.iter().all(|&w| w == 0)
    }

    pub(super) fn iter(&self) -> SetIter<'_> {
        SetIter { words: &self.0, idx: 0, cur: self.0.first().copied().unwrap_or(0) }
    }
}

/// 按 `trailing_zeros` 跳位遍历置位寄存器下标的零分配迭代器。
pub(super) struct SetIter<'a> {
    words: &'a [u64],
    idx: usize,
    cur: u64,
}

impl Iterator for SetIter<'_> {
    type Item = usize;

    #[inline]
    fn next(&mut self) -> Option<usize> {
        while self.cur == 0 {
            self.idx += 1;
            self.cur = *self.words.get(self.idx)?;
        }
        let tz = self.cur.trailing_zeros() as usize;
        self.cur &= self.cur - 1;
        Some(self.idx * 64 + tz)
    }
}

/// 单条指令预计算的寄存器读写效果（非调用指令零堆分配，写入至多 1 个寄存器）。
#[derive(Debug, Clone)]
pub(super) struct Effect {
    uses_inline: [i32; 3],
    uses_len: u8,
    uses_extra: Vec<i32>,
    pub(super) def: Option<i32>,
    pub(super) fu: bool,
    pub(super) fd: bool,
}

impl Effect {
    #[inline]
    fn inline(uses: &[i32], def: Option<i32>, fu: bool, fd: bool) -> Self {
        let mut uses_inline = [0i32; 3];
        let n = uses.len().min(3);
        uses_inline[..n].copy_from_slice(&uses[..n]);
        Self { uses_inline, uses_len: n as u8, uses_extra: Vec::new(), def, fu, fd }
    }

    #[inline]
    fn with_extra(uses: &[i32], extra: Vec<i32>, def: Option<i32>) -> Self {
        let mut uses_inline = [0i32; 3];
        let n = uses.len().min(3);
        uses_inline[..n].copy_from_slice(&uses[..n]);
        Self { uses_inline, uses_len: n as u8, uses_extra: extra, def, fu: false, fd: false }
    }

    #[inline]
    pub(super) fn uses(&self) -> impl Iterator<Item = i32> + '_ {
        self.uses_inline[..usize::from(self.uses_len)].iter().copied().chain(self.uses_extra.iter().copied())
    }

    #[inline]
    pub(super) fn uses_contains(&self, reg: i32) -> bool {
        self.uses_inline[..usize::from(self.uses_len)].contains(&reg) || self.uses_extra.contains(&reg)
    }

    #[inline]
    pub(super) fn uses_count(&self, reg: i32) -> usize {
        self.uses_inline[..usize::from(self.uses_len)].iter().filter(|&&u| u == reg).count() + self.uses_extra.iter().filter(|&&u| u == reg).count()
    }
}

/// 一条指令读、写哪些寄存器（标志是 0）。
pub(super) fn effects(x: &Ins) -> Effect {
    let r = |n: usize| match x.args.get(n) {
        Some(Operand::Reg(r)) => *r,
        _ => 0,
    };
    let list = || match x.args.last() {
        Some(Operand::Args(CallArgs::List(l))) => l.clone(),
        Some(Operand::Args(CallArgs::Expand(l))) => l.iter().map(|x| x.1).collect(),
        _ => Vec::new(),
    };
    let both = |u: &[i32], d: Option<i32>| Effect::inline(u, d, false, false);
    match x.op {
        "const" | "cl" | "global" => both(&[], Some(r(0))),
        "cp" => both(&[r(1)], Some(r(0))),
        "tt" | "tf" => Effect::inline(&[r(0)], None, false, true),
        "ceq" | "cdeq" | "clt" | "cgt" => Effect::inline(&[r(0), r(1)], None, false, true),
        "setf" | "setnf" => Effect::inline(&[], Some(r(0)), true, false),
        "nf" => Effect::inline(&[], None, true, true),
        "jf" | "jnf" => Effect::inline(&[], None, true, false),
        "lnot" | "inc" | "dec" | "bnot" | "typeof" | "eval" | "eexp" | "asc" | "chr" | "num" | "chs" | "inv" | "chkinv" | "int" | "real" | "str" | "octet" => {
            both(&[r(0)], Some(r(0)))
        }
        "incpd" | "decpd" | "gpd" | "gpds" | "typeofd" | "deld" | "incp" | "decp" | "getp" => both(&[r(1)], Some(r(0))),
        "incpi" | "decpi" | "gpi" | "gpis" | "typeofi" | "deli" => both(&[r(1), r(2)], Some(r(0))),
        "spd" | "spde" | "spdeh" | "spds" => both(&[r(0), r(2)], None),
        "spi" | "spie" | "spis" => both(&[r(0), r(1), r(2)], None),
        "setp" => both(&[r(0), r(1)], None),
        "chkins" | "chgthis" => both(&[r(0), r(1)], Some(r(0))),
        "call" | "new" | "calld" => Effect::with_extra(&[r(1)], list(), Some(r(0))),
        "calli" => Effect::with_extra(&[r(1), r(2)], list(), Some(r(0))),
        "srv" | "throw" => both(&[r(0)], None),
        "entry" => both(&[], Some(r(1))),
        "addci" => both(&[r(0), r(1)], None),
        op => {
            if let Some(a) = ARITH.iter().find(|a| [a.1, a.2, a.3, a.4].contains(&op)) {
                if op == a.1 {
                    return both(&[r(0), r(1)], Some(r(0)));
                }
                if op == a.2 {
                    return both(&[r(1), r(3)], Some(r(0)));
                }
                if op == a.3 {
                    return both(&[r(1), r(2), r(3)], Some(r(0)));
                }
                return both(&[r(1), r(2)], Some(r(0)));
            }
            both(&[], None)
        }
    }
}

pub(super) fn target(x: &Ins) -> Option<usize> {
    match x.args.first() {
        Some(Operand::Target(t)) => Some(*t),
        _ => None,
    }
}
