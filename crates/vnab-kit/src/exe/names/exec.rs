//! 一个函数的静态执行：从入口沿控制流走（条件跳转两边都走，同一处最多走 [`VISITS`] 遍），寄存器、栈、
//! 对象里的值能算就算；字符串常量、拼出来的名字跟着值走，流到读取函数（导入的、引擎给的、或摘要里说会把输入
//! 交给读取函数的函数）的名字参数就记下来。
//!
//! 约定（32 位 x86 代码的固定规律）：
//! - 栈地址是“相对函数入口时 esp 的偏移”；入口时 `[esp]` 是返回地址，`[esp+4]` 起是栈参数；
//! - 被调函数按它自己的 `ret N` 弹栈；导入函数、间接调用：后面紧跟 `add esp, N` 的是 cdecl（由那条指令弹），
//!   否则是 stdcall，回到这次调用压参数之前的栈位置（上一次调用返回、显式调整 esp、保存被调方寄存器之后）；
//! - ebx ebp esi edi 调用前后不变，eax 是返回值，ecx edx 调用后未知；
//! - 开头 40 条里、不调别的函数就把算好的值放进 esp（`xchg eax, esp`、`mov esp, ecx`）的是栈探测（`_chkstk`）：
//!   调用它等于 `sub esp, eax`。

use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use iced_x86::{FlowControl, Instruction, InstructionInfoFactory, Mnemonic, OpAccess, OpKind, Register};

use super::imports::{Filter, Imp};
use super::value::{Hole, Loc, Name, Part, Path, Root};
use super::{CallRec, Consumer, Ctx, LocalCache, SinkUse, Summary, Use, W};

/// 同一个块最多走几遍。
const VISITS: u8 = 2;
/// 一个函数最多执行多少条指令。
const STEPS: usize = 60_000;
/// 摘要里各项的上限。
const CAP: usize = 64;
/// 推断拼接时一个名字最多几段（也是记下的构造函数最多几个）。
const PARTS: usize = 8;
/// 代进调用处以后一个名字最多几段。
const LONG: usize = 24;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Base {
    Stack,
    /// 绝对地址（偏移就是地址）。
    Abs,
    /// 一次调用返回的对象（调用处）。
    Heap(u32),
    /// 输入出发的访问路径（项号）。
    Sym(u32),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum V {
    Unk,
    K(u32),
    /// 从文件 `va` 处读来的 `size` 个字节（还记得是哪来的）。
    B(u32, u8),
    P(Base, i32),
    /// 那个位置上字符串的结尾（NUL 处）+ 第三项。
    End(Base, i32, i32),
    /// 两个指针的差：前一个 − 后一个。
    Dlt(Base, i32, Base, i32),
    /// 那个位置上字符串的长度 + 第三项（`repne scas` 之后 `not ecx` 那样算出来的）。
    Len(Base, i32, i32),
    /// −（长度 + 第三项）：`or ecx,-1; repne scasb` 之后的 ecx。
    NLen(Base, i32, i32),
}

type Key = (Base, i32);

/// 一条返回路径：写的东西、返回值、交给别的函数（可能被改）或写成算不出的值的、输入所指的位置。
type Exit = (Vec<(Path, W)>, Option<W>, Vec<Path>);

#[derive(Clone)]
struct St {
    r: [V; 8],
    x: [V; 8],
    mem: Rc<HashMap<Key, (V, u8)>>,
    content: Rc<HashMap<Key, Name>>,
    /// 压这次调用的参数之前的栈位置。
    sync: i32,
    /// 走过回边之后在循环里（回边的目标到回边处）：名字不再改（只取第一圈的）。
    lp: Option<(u32, u32)>,
    /// 已经当参数传给过别的调用的位置（推断对象构造只认还没动过的）。
    touched: Rc<HashSet<Key>>,
    /// 按返回值推断出名字的对象（再被当构造的目标时以构造为准）。
    weak: Rc<HashSet<Key>>,
    frozen: bool,
}

const ESP: usize = 4;

fn gpr(r: Register) -> Option<(usize, u8)> {
    let full = r.full_register32();
    let i = match full {
        Register::EAX => 0,
        Register::ECX => 1,
        Register::EDX => 2,
        Register::EBX => 3,
        Register::ESP => 4,
        Register::EBP => 5,
        Register::ESI => 6,
        Register::EDI => 7,
        _ => return None,
    };
    Some((i, r.size() as u8))
}

fn xmm(r: Register) -> Option<usize> {
    let n = r.number();
    (r.is_xmm() && n < 8).then_some(n)
}

/// 一次执行的结果。
#[derive(Default)]
pub struct Out {
    pub sum: Summary,
    pub uses: Vec<Use>,
    pub gwrites: Vec<(Path, W)>,
    /// 调用时还没有摘要的直接调用目标。
    pub missing: Vec<u32>,
    pub watched: Vec<CallRec>,
    pub consumers: Vec<Consumer>,
    pub complete: bool,
}

pub struct Run<'c, 'a> {
    cx: &'c Ctx<'a>,
    cache: &'c LocalCache,
    entry: u32,
    terms: Vec<Path>,
    tix: HashMap<Path, u32>,
    markers: Vec<Path>,
    /// 调用处 → 那次调用的参数里的函数指针。
    produced: HashMap<u32, Vec<u32>>,
    info: InstructionInfoFactory,
    out: Out,
    /// 各条返回路径：(写的东西, 返回值)。
    exits: Vec<Exit>,
    /// 被截掉的路径装在输入所指位置里的名字。
    cuts: Vec<Vec<(Path, Name)>>,
    /// 有路径停在不返回的调用上。
    dead: bool,
}

impl<'c, 'a> Run<'c, 'a> {
    pub fn new(cx: &'c Ctx<'a>, cache: &'c LocalCache, entry: u32, markers: Vec<Path>) -> Self {
        Run {
            cx,
            cache,
            entry,
            terms: Vec::new(),
            tix: HashMap::new(),
            markers,
            produced: HashMap::new(),
            info: InstructionInfoFactory::new(),
            out: Out::default(),
            exits: Vec::new(),
            cuts: Vec::new(),
            dead: false,
        }
    }

    fn term(&mut self, p: Path) -> u32 {
        if let Some(&t) = self.tix.get(&p) {
            return t;
        }
        let t = self.terms.len() as u32;
        self.terms.push(p.clone());
        self.tix.insert(p, t);
        t
    }

    fn sym(&mut self, p: Path) -> V {
        if p.steps.len() > 4 {
            return V::Unk;
        }
        if let (Root::Glob(a), true) = (&p.root, p.steps.is_empty()) {
            return V::K(a.wrapping_add(p.off as u32));
        }
        let off = p.off;
        let t = self.term(Path { off: 0, ..p });
        V::P(Base::Sym(t), off)
    }

    fn path_of(&self, v: V) -> Option<Path> {
        match v {
            V::K(a) => Some(Path::glob(a)),
            V::B(..) => self.kval(v).map(Path::glob),
            V::P(Base::Sym(t), o) => Some(self.terms[t as usize].plus(o)),
            _ => None,
        }
    }

    fn kval(&self, v: V) -> Option<u32> {
        match v {
            V::K(a) => Some(a),
            V::B(va, n) => self.cx.file_int(va, n),
            _ => None,
        }
    }

    fn ptr(&self, v: V) -> Option<Key> {
        match v {
            V::P(b, o) => Some((b, o)),
            V::K(_) | V::B(..) => self.kval(v).map(|a| (Base::Abs, a as i32)),
            _ => None,
        }
    }

    fn add(&self, v: V, k: i32) -> V {
        match v {
            V::K(a) => V::K(a.wrapping_add(k as u32)),
            V::B(..) => self.kval(v).map_or(V::Unk, |a| V::K(a.wrapping_add(k as u32))),
            V::P(b, o) => V::P(b, o.wrapping_add(k)),
            V::End(b, o, d) => V::End(b, o, d.wrapping_add(k)),
            V::Dlt(db, d, sb, s) => V::Dlt(db, d.wrapping_add(k), sb, s),
            V::Len(b, o, x) => V::Len(b, o, x.wrapping_add(k)),
            V::NLen(b, o, x) => V::NLen(b, o, x.wrapping_sub(k)),
            _ => V::Unk,
        }
    }

    fn add2(&self, a: V, b: V) -> V {
        if let Some(k) = self.kval(b) {
            return self.add(a, k as i32);
        }
        if let Some(k) = self.kval(a) {
            return self.add(b, k as i32);
        }
        match (a, b) {
            (V::Dlt(db, d, sb, s), V::P(pb, p)) | (V::P(pb, p), V::Dlt(db, d, sb, s)) if pb == sb => V::P(db, d.wrapping_add(p.wrapping_sub(s))),
            _ => V::Unk,
        }
    }

    fn sub2(&self, a: V, b: V) -> V {
        if let Some(k) = self.kval(b) {
            return self.add(a, (k as i32).wrapping_neg());
        }
        // 字符串结尾 − 长度 = 开头（`repne scasb; not ecx; sub edi, ecx`）。
        if let (V::End(b1, o1, d), V::Len(b2, o2, k)) = (a, b)
            && (b1, o1) == (b2, o2)
        {
            return V::P(b1, o1.wrapping_add(d).wrapping_sub(k));
        }
        let (Some(x), Some(y)) = (self.ptr(a), self.ptr(b)) else { return V::Unk };
        if x.0 == y.0 { V::K(x.1.wrapping_sub(y.1) as u32) } else { V::Dlt(x.0, x.1, y.0, y.1) }
    }

    fn mark_reg(&mut self, v: V, i: usize) {
        if let V::P(Base::Sym(t), _) = v
            && let Some(p) = self.terms.get(t as usize)
            && p.root == Root::In(Loc::Reg(i as u8))
            && p.steps.is_empty()
        {
            self.out.sum.reg_in |= 1 << i;
        }
    }

    fn reg(&mut self, st: &St, r: Register) -> V {
        let Some((i, size)) = gpr(r) else { return V::Unk };
        let v = st.r[i];
        self.mark_reg(v, i);
        match v {
            _ if size == 4 => v,
            // 字符串常量按 1 / 2 字节搬的那几条：值记得是哪来的。
            V::B(va, n) if n == size => V::B(va, n),
            _ => V::Unk,
        }
    }

    fn set(&self, st: &mut St, r: Register, v: V) {
        if let Some((i, size)) = gpr(r) {
            st.r[i] = match v {
                _ if size == 4 => v,
                V::B(..) => v,
                _ => V::Unk,
            };
        } else if let Some(x) = xmm(r) {
            st.x[x] = v;
        }
    }

    fn addr(&mut self, st: &St, i: &Instruction) -> V {
        if matches!(i.memory_segment(), Register::FS | Register::GS) {
            return V::Unk;
        }
        let disp = i.memory_displacement32() as i32;
        let base = match i.memory_base() {
            Register::None => V::K(0),
            Register::EIP => return V::Unk,
            r => self.reg(st, r),
        };
        let mut a = self.add(base, disp);
        if i.memory_base() == Register::None {
            a = V::K(disp as u32);
        }
        match i.memory_index() {
            Register::None => a,
            r => {
                let x = self.reg(st, r);
                match (self.kval(x), i.memory_index_scale()) {
                    (Some(k), s) => self.add(a, (k as i32).wrapping_mul(s as i32)),
                    (None, 1) => self.add2(a, x),
                    _ => V::Unk,
                }
            }
        }
    }

    fn load(&mut self, st: &St, a: V, size: u8) -> V {
        let Some((b, o)) = self.ptr(a) else { return V::Unk };
        if let Some(&(v, n)) = st.mem.get(&(b, o)) {
            return if n >= size {
                match v {
                    V::B(va, _) => V::B(va, size),
                    _ if n == size => v,
                    _ => V::Unk,
                }
            } else {
                V::Unk
            };
        }
        match b {
            Base::Abs => {
                let at = o as u32;
                if self.cx.file_int(at, size.min(4)).is_some() && !self.cx.written(at) {
                    V::B(at, size)
                } else if size == 4 && self.cx.img.is_data(at) {
                    self.sym(Path::glob(at).load(0))
                } else {
                    V::Unk
                }
            }
            Base::Sym(t) if size == 4 => {
                let p = self.terms[t as usize].load(o);
                self.sym(p)
            }
            Base::Stack if o >= 4 && size == 4 => {
                self.out.sum.args = self.out.sum.args.max(o.saturating_add(4));
                self.sym(Path::input(Loc::Arg(o)))
            }
            _ => V::Unk,
        }
    }

    fn store(&self, st: &mut St, a: V, size: u8, v: V) {
        // 往字符串结尾写常量的字节：接在后面（`mov [结尾], [常量]` 一段段搬）；搬同一个常量后面几段的不用管。
        if let V::End(b, o, d) = a {
            if let V::B(va, _) = v
                && d == 0
                && self.cache.literal(self.cx, va)
            {
                let head = st.content.get(&(b, o)).cloned().or_else(|| self.content_at(st, V::P(b, o)));
                let joined = head.map(|h| h.then(&Name::one(Part::Mem(va))));
                Self::content_set(st, (b, o), joined);
            }
            return;
        }
        let Some(k) = self.ptr(a) else { return };
        let mem = Rc::make_mut(&mut st.mem);
        mem.insert(k, (v, size));
        // 按返回值推断出名字的字符串对象（`TJSAllocVariantString` 给的），开头的 4 字节写成算不出的数（引用计数加一减一：
        // `inc [eax]`、`dec ecx; mov [eax], ecx`）：数变了，对象装的名字没变。
        if v == V::Unk && size == 4 && st.weak.contains(&k) {
            return;
        }
        if st.content.contains_key(&k) {
            Rc::make_mut(&mut st.content).remove(&k);
        }
    }

    fn arg(&mut self, st: &St, l: Loc) -> V {
        match l {
            Loc::Reg(r) => st.r.get(usize::from(r)).copied().unwrap_or(V::Unk),
            Loc::Arg(k) => {
                let esp = st.r[ESP];
                let a = self.add(esp, k.wrapping_sub(4));
                self.load(st, a, 4)
            }
        }
    }

    fn marker(&self, v: V) -> Option<Name> {
        if self.markers.is_empty() {
            return None;
        }
        let p = self.path_of(v)?;
        self.markers.contains(&p).then(|| Name::one(Part::Hole(Hole::Marker(0))))
    }

    /// `v` 所指位置上的字符串（不解引用）。
    fn content_at(&self, st: &St, v: V) -> Option<Name> {
        if let Some(n) = self.marker(v) {
            return Some(n);
        }
        let k = self.ptr(v)?;
        if let Some(n) = st.content.get(&k) {
            return Some(n.clone());
        }
        if let Some((V::B(va, _), _)) = st.mem.get(&k)
            && self.cache.literal(self.cx, *va)
        {
            return Some(Name::one(Part::Mem(*va)));
        }
        match k.0 {
            Base::Abs => {
                let a = k.1 as u32;
                if self.cache.literal(self.cx, a) && !self.cx.written(a) {
                    Some(Name::one(Part::Mem(a)))
                } else if self.cx.img.is_data(a) || self.cx.img.writable(a) {
                    Some(Name::one(Part::Of(Path::glob(a))))
                } else {
                    None
                }
            }
            Base::Sym(t) => Some(Name::one(Part::Of(self.terms[t as usize].plus(k.1)))),
            _ => None,
        }
    }

    /// `v` 当名字用时是什么：所指的字符串，或者所指位置存着的指针所指的字符串（对象里放着字符串）。
    fn name_of(&mut self, st: &St, v: V) -> Option<Name> {
        if let Some(n) = self.content_at(st, v) {
            return Some(n);
        }
        let k = self.ptr(v)?;
        let inner = match st.mem.get(&k) {
            Some(&(x, 4)) => x,
            _ => return None,
        };
        let inner = match inner {
            V::B(..) => self.kval(inner).map_or(V::Unk, V::K),
            x => x,
        };
        self.content_at(st, inner)
    }

    fn inst(&mut self, st: &St, p: &Path) -> V {
        let mut v = match p.root {
            Root::In(l) => self.arg(st, l),
            Root::Glob(a) => V::K(a),
        };
        for &s in &p.steps {
            let a = self.add(v, s);
            v = self.load(st, a, 4);
        }
        self.add(v, p.off)
    }

    /// 摘要里的名字换成调用处的。
    fn resolve(&mut self, st: &St, n: &Name) -> Name {
        let mut out = Name { parts: Vec::new(), loose: n.loose, built: n.built.clone() };
        for p in &n.parts {
            match p {
                Part::Of(path) if path.is_input() => {
                    let v = self.inst(st, path);
                    match self.name_of(st, v) {
                        Some(m) => {
                            out.loose |= m.loose;
                            out.built.extend(m.built.into_iter().filter(|f| !n.built.contains(f)));
                            out.parts.extend(m.parts);
                        }
                        None => out.parts.push(Part::Hole(Hole::Unknown)),
                    }
                }
                Part::Hole(Hole::Marker(_)) => out.parts.push(p.clone()),
                _ => out.parts.push(p.clone()),
            }
        }
        // 拼接一层层代进去会越接越长：超过 [`LONG`] 段的说不清是什么，整个算不出。
        if out.parts.len() > LONG {
            out.parts = vec![Part::Hole(Hole::Unknown)];
        }
        let mut seen = HashSet::new();
        out.built.retain(|f| seen.insert(*f));
        out.built.truncate(PARTS);
        out
    }

    fn use_name(&mut self, n: Name, w: u8, sites: Vec<u32>, reader: usize) {
        if !n.useful() || n.marker().is_some() {
            return;
        }
        if n.has_input() {
            let s = &mut self.out.sum.sinks;
            if s.len() < CAP && !s.iter().any(|x| x.name == n && x.reader == reader) {
                s.push(SinkUse { name: n, w, sites, reader });
            }
        } else if self.out.uses.len() < 4 * CAP {
            self.out.uses.push(Use { name: n, w, sites, reader, func: self.entry });
        }
    }

    fn content_set(st: &mut St, k: Key, n: Option<Name>) {
        if st.frozen {
            return;
        }
        let c = Rc::make_mut(&mut st.content);
        match n {
            Some(n) => {
                c.insert(k, n);
            }
            None => {
                c.remove(&k);
            }
        }
    }

    /// 把 `n` 写到 `dst`：`dst` 是某个字符串的结尾时接在后面。
    fn write_name(&mut self, st: &mut St, dst: V, n: Option<Name>) {
        if let V::End(b, o, 0) = dst {
            let head = st.content.get(&(b, o)).cloned().or_else(|| self.content_at(st, V::P(b, o)));
            let joined = match (head, n) {
                (Some(h), Some(t)) => Some(h.then(&t)),
                (Some(h), None) => Some(h.then(&Name::one(Part::Hole(Hole::Unknown)))),
                _ => None,
            };
            let key = (b, o);
            Self::content_set(st, key, joined);
        } else if let Some(k) = self.ptr(dst) {
            Self::content_set(st, k, n);
        }
    }

    pub fn exec(mut self) -> Out {
        self.out.complete = true;
        let mut init = St {
            r: [V::Unk; 8],
            x: [V::Unk; 8],
            mem: Rc::default(),
            content: Rc::default(),
            sync: 0,
            lp: None,
            frozen: false,
            touched: Rc::default(),
            weak: Rc::default(),
        };
        for i in 0..8 {
            init.r[i] = if i == ESP { V::P(Base::Stack, 0) } else { self.sym(Path::input(Loc::Reg(i as u8))) };
        }
        let mut work = vec![(self.entry, init)];
        let mut visits: HashMap<u32, u8> = HashMap::new();
        let mut targets: HashSet<u32> = HashSet::from([self.entry]);
        let mut steps = 0usize;
        'paths: while let Some((mut ip, mut st)) = work.pop() {
            let mut first = true;
            loop {
                if first || targets.contains(&ip) {
                    let n = visits.entry(ip).or_insert(0);
                    if *n >= VISITS {
                        self.cut(&st);
                        continue 'paths;
                    }
                    *n += 1;
                }
                first = false;
                st.frozen = match st.lp {
                    Some((lo, hi)) if ip >= lo && ip <= hi => true,
                    Some(_) => {
                        st.lp = None;
                        false
                    }
                    None => false,
                };
                if let Some(next) = self.idiom(&mut st, ip) {
                    ip = next;
                    first = true;
                    continue;
                }
                let Some(i) = self.cache.fetch(self.cx, ip) else { continue 'paths };
                steps += 1;
                if steps > STEPS {
                    self.out.complete = false;
                    break 'paths;
                }
                let next = i.next_ip32();
                match i.flow_control() {
                    FlowControl::Next => {
                        self.step(&mut st, &i);
                        ip = next;
                    }
                    FlowControl::Return => {
                        if self.out.sum.pops.is_none() {
                            self.out.sum.pops = Some(if i.op_count() > 0 { i.immediate16() } else { 0 });
                        }
                        self.exit(&st);
                        continue 'paths;
                    }
                    FlowControl::UnconditionalBranch if i.op0_kind() == OpKind::NearBranch32 => {
                        let t = i.near_branch32();
                        if t != self.entry && self.cx.is_start(t) {
                            let pops = self.call(&mut st, &i, ip, Some(t));
                            if self.out.sum.pops.is_none() {
                                self.out.sum.pops = pops;
                            }
                            self.exit(&st);
                            continue 'paths;
                        }
                        targets.insert(t);
                        if t <= ip {
                            st.lp = Some(st.lp.map_or((t, ip), |(lo, hi)| (lo.min(t), hi.max(ip))));
                        }
                        ip = t;
                        first = true;
                    }
                    FlowControl::ConditionalBranch if i.op0_kind() == OpKind::NearBranch32 => {
                        let t = i.near_branch32();
                        targets.insert(t);
                        let mut taken = st.clone();
                        if t <= ip {
                            taken.lp = Some(taken.lp.map_or((t, ip), |(lo, hi)| (lo.min(t), hi.max(ip))));
                        }
                        work.push((t, taken));
                        ip = next;
                    }
                    FlowControl::IndirectBranch => {
                        if i.op0_kind() == OpKind::Memory && i.memory_base() == Register::None {
                            if i.memory_index() == Register::None {
                                // jmp [导入] = 尾调用。
                                let pops = self.call(&mut st, &i, ip, None);
                                if self.out.sum.pops.is_none() {
                                    self.out.sum.pops = pops;
                                }
                                self.exit(&st);
                            } else if i.memory_index_scale() == 4 {
                                let t = i.memory_displacement32();
                                for x in 0..256u32 {
                                    let Some(addr) = t.checked_add(4 * x) else { break };
                                    match self.cx.img.u32(addr) {
                                        Some(a) if self.cx.img.is_code(a) => {
                                            if targets.insert(a) {
                                                work.push((a, st.clone()));
                                            }
                                        }
                                        _ => break,
                                    }
                                }
                            }
                        }
                        continue 'paths;
                    }
                    FlowControl::Call | FlowControl::IndirectCall => {
                        if i.op0_kind() == OpKind::NearBranch32 && i.near_branch32() == next {
                            // call $+5：压下一条的地址。
                            let esp = self.add(st.r[ESP], -4);
                            st.r[ESP] = esp;
                            self.store(&mut st, esp, 4, V::K(next));
                        } else {
                            self.call(&mut st, &i, ip, None);
                            // 不返回的函数（抛异常、退出）：这条路径到此为止，后面的不算（不然抛出去的错误信息会被当成接着用的名字）。
                            if i.op0_kind() == OpKind::NearBranch32 && self.cx.sums.get(&i.near_branch32()).is_some_and(|s| s.noreturn) {
                                self.dead = true;
                                continue 'paths;
                            }
                            // 调用后面紧跟着 int3 / ud2：被调的不返回（编译器知道它是 noreturn）。
                            if self.cache.fetch(self.cx, next).is_some_and(|n| matches!(n.mnemonic(), Mnemonic::Int3 | Mnemonic::Ud2)) {
                                self.dead = true;
                                continue 'paths;
                            }
                        }
                        ip = next;
                    }
                    _ => continue 'paths,
                }
            }
        }
        // 一条返回的路径都没有、走完了、而且有路径停在不返回的调用上：这个函数不返回。
        let noreturn = self.out.sum.pops.is_none() && self.out.complete && self.dead && self.exits.is_empty();
        self.finish_exits();
        self.out.sum.chkstk = self.chkstk();
        self.out.sum.noreturn = noreturn;
        self.out
    }

    /// 函数开头有 `xchg eax, esp`：栈探测。
    fn chkstk(&self) -> bool {
        let mut ip = self.entry;
        for _ in 0..40 {
            let Some(i) = self.cache.fetch(self.cx, ip) else { return false };
            if i.mnemonic() == Mnemonic::Xchg && i.op0_kind() == OpKind::Register && i.op1_kind() == OpKind::Register {
                let (a, b) = (i.op0_register(), i.op1_register());
                if (a == Register::EAX && b == Register::ESP) || (a == Register::ESP && b == Register::EAX) {
                    return true;
                }
            }
            // 老一些的写法：`mov esp, ecx`（算好的新栈顶；`mov esp, ebp` 是收尾，不算）。
            if i.mnemonic() == Mnemonic::Mov
                && i.op0_kind() == OpKind::Register
                && i.op0_register() == Register::ESP
                && i.op1_kind() == OpKind::Register
                && !matches!(i.op1_register(), Register::EBP | Register::ESP)
            {
                return true;
            }
            if matches!(i.flow_control(), FlowControl::Call | FlowControl::IndirectCall) {
                return false;
            }
            if i.flow_control() == FlowControl::Return {
                return false;
            }
            ip = i.next_ip32();
        }
        false
    }

    fn wval(&self, v: V) -> Option<W> {
        match v {
            V::K(a) if self.cx.img.is_data(a) || self.cache.literal(self.cx, a) => Some(W::Val(Path::glob(a))),
            V::B(..) => self.kval(v).filter(|&a| self.cx.img.is_data(a)).map(|a| W::Val(Path::glob(a))),
            V::P(Base::Sym(t), o) => Some(W::Val(self.terms[t as usize].plus(o))),
            _ => None,
        }
    }

    fn put_write(&mut self, target: Path, w: W) {
        let input = target.is_input()
            || match &w {
                W::Val(p) => p.is_input(),
                W::Content(n) => n.has_input(),
            };
        if input {
            let s = &mut self.out.sum.writes;
            if s.len() < CAP && !s.iter().any(|x| x.0 == target && x.1 == w) {
                s.push((target, w));
            }
        } else if self.out.gwrites.len() < 4 * CAP && !self.out.gwrites.iter().any(|x| x.0 == target && x.1 == w) {
            self.out.gwrites.push((target, w));
        }
    }

    /// 一条路径因为同一处走够了遍数被截掉：记下它这时装在输入所指位置里的名字（[`Self::finish_exits`] 拿来对照）。
    fn cut(&mut self, st: &St) {
        if self.cuts.len() >= CAP {
            return;
        }
        let names: Vec<(Path, Name)> = self
            .writes(st)
            .into_iter()
            .filter_map(|(t, w)| match w {
                W::Content(n) => Some((t, n)),
                W::Val(_) => None,
            })
            .collect();
        if !names.is_empty() {
            self.cuts.push(names);
        }
    }

    /// 函数返回时：写到输入所指、全局变量里的东西，返回值。
    fn exit(&mut self, st: &St) {
        let writes = self.writes(st);
        self.exit_with(st, writes);
    }

    /// 这条路径写到输入所指、全局变量里的东西。
    fn writes(&self, st: &St) -> Vec<(Path, W)> {
        let mut writes = Vec::new();
        for (&(b, o), &(v, size)) in st.mem.iter() {
            let target = match b {
                Base::Sym(t) => self.terms[t as usize].plus(o),
                // 全局变量在映像的可写节里；别的绝对地址（算错的常数）不是。
                Base::Abs if self.cx.img.writable(o as u32) => Path::glob(o as u32),
                _ => continue,
            };
            if size != 4 {
                continue;
            }
            if let Some(w) = self.wval(v) {
                writes.push((target.clone(), w));
            }
            if let V::P(Base::Heap(h), 0) = v {
                for (&(hb, k), n) in st.content.iter() {
                    if hb == Base::Heap(h) {
                        writes.push((target.load(0).plus(k), W::Content(n.clone())));
                    }
                }
            }
        }
        for (&(b, o), n) in st.content.iter() {
            let target = match b {
                Base::Sym(t) => self.terms[t as usize].plus(o),
                Base::Abs if self.cx.img.writable(o as u32) => Path::glob(o as u32),
                _ => continue,
            };
            if n.useful() {
                writes.push((target, W::Content(n.clone())));
            }
        }
        writes.sort_by(|a, b| a.0.cmp(&b.0));
        writes
    }

    fn exit_with(&mut self, st: &St, writes: Vec<(Path, W)>) {
        let eax = st.r[0];
        let ret = match eax {
            V::P(Base::Heap(h), 0) => st.content.get(&(Base::Heap(h), 0)).filter(|n| n.useful()).cloned().map(W::Content),
            _ => self.wval(eax),
        };
        // 这条路径上当参数交给别的函数（可能被改）的、输入所指的位置。
        // 和写成算不出的值的。
        let mut touched: Vec<Path> = st
            .touched
            .iter()
            .filter_map(|&(b, o)| match b {
                Base::Sym(t) => Some(self.terms[t as usize].plus(o)),
                _ => None,
            })
            .collect();
        for (&(b, o), &(v, _)) in st.mem.iter() {
            if let Base::Sym(t) = b
                && self.wval(v).is_none()
            {
                touched.push(self.terms[t as usize].plus(o));
            }
        }
        self.exits.push((writes, ret, touched));
    }

    /// 各条返回路径的结果合成摘要：写的东西各条路径合起来，但某条路径把那个位置交给了别的函数、自己又没写它的，
    /// 在那条路径上值算不出，这一项不算（调用者照摘要改，不能是只在某些路径上才对的）；返回值各条路径一样才算。
    fn finish_exits(&mut self) {
        let exits = std::mem::take(&mut self.exits);
        let cuts = std::mem::take(&mut self.cuts);
        let mut seen: HashSet<(Path, W)> = HashSet::new();
        let mut all: Vec<(Path, W)> = Vec::new();
        for (w, _, _) in &exits {
            for x in w {
                if seen.insert(x.clone()) {
                    all.push(x.clone());
                }
            }
        }
        // 某条路径把某位置交给别的函数或改成了算不出的值、且那条路径自己没有写该位置时，这一项不算。
        let mut killed: HashSet<&Path> = HashSet::new();
        for (w, _, touched) in &exits {
            let written: HashSet<&Path> = w.iter().map(|y| &y.0).collect();
            for t in touched {
                if !written.contains(t) {
                    killed.insert(t);
                }
            }
        }
        all.retain(|x| !killed.contains(&x.0));
        // 同一个位置在不同的路径上装了不同的名字（`左 + 右` 在左边为空的分支里只是右边）：路径上不一样的那段算不出。
        let mut merged: Vec<(Path, W)> = Vec::new();
        let mut content_idx: HashMap<Path, usize> = HashMap::new();
        for (t, w) in all {
            match w {
                W::Content(b) => {
                    if let Some(&idx) = content_idx.get(&t)
                        && let W::Content(a) = &mut merged[idx].1
                    {
                        *a = differ(a, &b);
                    } else {
                        content_idx.insert(t.clone(), merged.len());
                        merged.push((t, W::Content(b)));
                    }
                }
                other => merged.push((t, other)),
            }
        }
        // 走够遍数被截掉的路径（没走到返回）在同一个位置装着别的名字时也算不一样（那条路径走下去多半就是这样返回的）；
        // 它没装名字的位置不管（不知道后面写不写）。
        for (t, w) in &mut merged {
            if let W::Content(a) = w {
                for (_, b) in cuts.iter().flatten().filter(|(c, _)| c == t) {
                    *a = differ(a, b);
                }
            }
        }
        for (t, w) in merged {
            self.put_write(t, w);
        }
        let rets: Vec<&W> = exits.iter().filter_map(|e| e.1.as_ref()).collect();
        self.out.sum.ret = match rets.first() {
            Some(r) if rets.iter().all(|x| x == r) && rets.len() == exits.len() => Some((*r).clone()),
            _ => None,
        };
    }

    /// 被调函数的输入（寄存器按 eax ecx edx 的顺序，然后是栈参数）。
    fn inputs(sum: &Summary) -> Vec<Loc> {
        let mut v: Vec<Loc> = [0u8, 1, 2].iter().filter(|&&r| sum.reg_in & (1 << r) != 0).map(|&r| Loc::Reg(r)).collect();
        let mut k = 4;
        while k < sum.args.min(0x40) {
            v.push(Loc::Arg(k));
            k += 4;
        }
        v
    }

    /// 调用：`forced` 是尾调用的目标。返回被调函数弹的字节数（知道的话）。
    fn call(&mut self, st: &mut St, i: &Instruction, site: u32, forced: Option<u32>) -> Option<u16> {
        enum T {
            Func(u32),
            Imp(u32),
            Unknown,
        }
        let target = if let Some(f) = forced {
            T::Func(f)
        } else {
            match i.op0_kind() {
                OpKind::NearBranch32 => T::Func(i.near_branch32()),
                OpKind::Memory => {
                    let a = self.addr(st, i);
                    match self.kval(a) {
                        Some(slot) if self.cx.img.import(slot).is_some() => T::Imp(slot),
                        _ => {
                            let v = self.load(st, a, 4);
                            match self.kval(v) {
                                Some(f) if self.cx.img.is_code(f) => T::Func(f),
                                _ => T::Unknown,
                            }
                        }
                    }
                }
                OpKind::Register => {
                    let v = self.reg(st, i.op0_register());
                    match (v, self.kval(v)) {
                        // `mov esi, [导入]; call esi`。
                        (V::B(slot, 4), _) if self.cx.img.import(slot).is_some() => T::Imp(slot),
                        (_, Some(f)) if self.cx.img.is_code(f) => T::Func(f),
                        _ => T::Unknown,
                    }
                }
                _ => T::Unknown,
            }
        };
        let target = match target {
            T::Func(f) => match self.cx.thunk(f) {
                Some(slot) => T::Imp(slot),
                None => T::Func(f),
            },
            t => t,
        };
        // 参数里的函数指针（构造原生方法对象之类）。
        // 这次调用的参数：被调函数读的寄存器（不知道就是 eax ecx edx），和这次调用压的栈参数（上一次同步点之后压的）。
        let regs = match &target {
            T::Func(f) => self.cx.sums.get(f).map_or(7, |s| s.reg_in & 7),
            _ => 7,
        };
        let mut window: Vec<(Loc, V)> = (0..3u8).filter(|r| regs & (1 << r) != 0).map(|r| (Loc::Reg(r), st.r[usize::from(r)])).collect();
        let pushed = match st.r[ESP] {
            V::P(Base::Stack, o) => (st.sync.saturating_sub(o) / 4).clamp(0, 8),
            _ => 8,
        };
        for k in 0..pushed {
            let l = Loc::stack(k);
            window.push((l, self.arg(st, l)));
        }
        let codes: Vec<u32> = window.iter().filter_map(|(_, v)| self.kval(*v)).filter(|&a| self.cx.img.is_code(a)).collect();
        if !codes.is_empty() {
            self.produced.insert(site, codes);
        }
        if !self.cx.watch.is_empty() || !self.cx.watch_callees.is_empty() {
            let callee = match &target {
                T::Func(f) => Some(*f),
                _ => None,
            };
            self.watch(st, site, callee, &window);
        }
        // MSVC 的 cdecl 清栈除了 `add esp, N`，单/双参数也常用 1 字节的 `pop ecx` / `pop edx`。
        let cdecl = self.cache.fetch(self.cx, i.next_ip32()).is_some_and(|n| {
            (n.mnemonic() == Mnemonic::Add && n.op0_register() == Register::ESP)
                || (n.mnemonic() == Mnemonic::Pop && n.op0_kind() == OpKind::Register && matches!(n.op0_register(), Register::ECX | Register::EDX))
        });
        let mut ret = V::P(Base::Heap(site), 0);
        let pops = match target {
            T::Func(f) => {
                let empty = Summary::default();
                let sum = match self.cx.sums.get(&f) {
                    Some(s) => s,
                    None => {
                        self.out.missing.push(f);
                        &empty
                    }
                };
                if sum.chkstk {
                    if let Some(k) = self.kval(st.r[0]) {
                        st.r[ESP] = self.add(st.r[ESP], (k as i32).wrapping_neg());
                    }
                    st.sync = match st.r[ESP] {
                        V::P(Base::Stack, o) => o,
                        _ => st.sync,
                    };
                    return Some(0);
                }
                if let Some(rs) = self.cx.readers.get(&f) {
                    for &(l, w, label) in rs {
                        let v = self.arg(st, l);
                        if let Some(n) = self.name_of(st, v) {
                            self.use_name(n, w, vec![site], label);
                        }
                    }
                }
                for su in &sum.sinks {
                    let n = self.resolve(st, &su.name);
                    let mut sites = vec![site];
                    sites.extend(su.sites.iter().copied().take(7));
                    self.use_name(n, su.w, sites, su.reader);
                }
                if !self.markers.is_empty() {
                    for l in Self::inputs(sum) {
                        let v = self.arg(st, l);
                        if let Some(level) = self.name_of(st, v).and_then(|n| n.marker()) {
                            self.out.consumers.push(Consumer { func: self.entry, site, callee: f, input: l, level });
                        }
                    }
                }
                let mut written = HashSet::new();
                for (t, w) in &sum.writes {
                    let tv = self.inst(st, t);
                    let Some(k) = self.ptr(tv) else { continue };
                    match w {
                        W::Content(n) => {
                            let n = self.resolve(st, n);
                            Self::content_set(st, k, Some(n));
                            written.insert(k);
                        }
                        W::Val(p) => {
                            let v = self.inst(st, p);
                            Rc::make_mut(&mut st.mem).insert(k, (v, 4));
                        }
                    }
                }
                if self.cx.infer {
                    self.infer(st, f, sum, &written);
                }
                match &sum.ret {
                    Some(W::Content(n)) => {
                        let n = self.resolve(st, n);
                        Self::content_set(st, (Base::Heap(site), 0), Some(n));
                    }
                    Some(W::Val(p)) => ret = self.inst(st, p),
                    None if self.cx.infer => self.infer_ret(st, f, sum, site),
                    None => {}
                }
                sum.pops
            }
            T::Imp(slot) => {
                self.import(st, slot, site);
                if cdecl { Some(0) } else { None }
            }
            T::Unknown => {
                if cdecl {
                    Some(0)
                } else {
                    None
                }
            }
        };
        st.r[ESP] = match pops {
            Some(n) => self.add(st.r[ESP], i32::from(n)),
            None => V::P(Base::Stack, st.sync),
        };
        if let V::P(Base::Stack, o) = st.r[ESP] {
            st.sync = o;
        }
        let keys: Vec<Key> = window.iter().filter_map(|(_, v)| self.ptr(*v)).filter(|k| matches!(k.0, Base::Stack | Base::Heap(_))).collect();
        if !keys.is_empty() {
            Rc::make_mut(&mut st.touched).extend(keys);
        }
        st.r[0] = ret;
        st.r[1] = V::Unk;
        st.r[2] = V::Unk;
        st.x = [V::Unk; 8];
        pops
    }

    fn watch(&mut self, st: &St, site: u32, callee: Option<u32>, window: &[(Loc, V)]) {
        let mut hit = callee.is_some_and(|c| self.cx.watch_callees.contains(&c));
        let mut args = Vec::new();
        for &(l, v) in window {
            let text = self.kval(v).and_then(|a| self.cache.text(self.cx, a, 2).or_else(|| self.cache.text(self.cx, a, 1)));
            if text.as_ref().is_some_and(|t| self.cx.watch.contains(t)) {
                hit = true;
            }
            let code = match v {
                V::P(Base::Heap(s), 0) => self.produced.get(&s).cloned().unwrap_or_default(),
                _ => self.kval(v).filter(|&a| self.cx.img.is_code(a)).into_iter().collect(),
            };
            args.push(super::ArgRec { input: l, text, code });
        }
        let _ = st;
        if hit {
            self.out.watched.push(CallRec { func: self.entry, site, callee, args });
        }
    }

    /// 推断：只收名字（别的输入是常数）、返回新对象的函数，返回的对象带上这些名字：一个名字是装进对象
    /// （`TJSAllocVariantString(L"…")`），几个名字按输入的先后接起来（拼接两个字符串的 `TJSAllocVariantString(左, 右)`）。
    /// 有算不出名字的输入时不推断。
    fn infer_ret(&mut self, st: &mut St, f: u32, sum: &Summary, site: u32) {
        let ins = Self::inputs(sum);
        let mut names: Vec<Name> = Vec::new();
        for l in ins {
            let v = self.arg(st, l);
            match v {
                V::K(a) if !self.cx.img.is_data(a) && !self.cache.literal(self.cx, a) => continue,
                V::B(..) => continue,
                _ => {}
            }
            match self.name_of(st, v) {
                Some(n) if n.useful() || n.marker().is_some() => names.push(n),
                _ => return,
            }
        }
        // 待查输入（找读取函数用）只认原样装进对象的那一种：拼接出来的不是“这个输入”本身。
        if names.len() > 1 && names.iter().any(|n| n.marker().is_some()) {
            return;
        }
        // 拼出来的名字一层层传上去会越接越长（循环里的 `s = s + x`）：段数超过 [`PARTS`] 的不推断。
        if names.iter().map(|n| n.parts.len()).sum::<usize>() > PARTS {
            return;
        }
        let mut it = names.into_iter();
        let Some(first) = it.next() else { return };
        let mut n = it.fold(first, |a, b| a.then(&b));
        for p in &mut n.parts {
            if let Part::Hole(Hole::Marker(m)) = p {
                *m = m.saturating_add(1);
            }
        }
        n.built.push(f);
        Self::content_set(st, (Base::Heap(site), 0), Some(n));
        Rc::make_mut(&mut st.weak).insert((Base::Heap(site), 0));
    }

    /// 推断：被调函数第一个输入是还没有名字的栈上 / 新对象的指针，其他输入里有名字时，对象带上这些名字。
    fn infer(&mut self, st: &mut St, f: u32, sum: &Summary, written: &HashSet<Key>) {
        let ins = Self::inputs(sum);
        let Some((&first, rest)) = ins.split_first() else { return };
        // 第一个输入本身会被当名字交给读取函数（被调的是读取函数一类）：它是名字，不是要装名字的对象。
        let named = |p: &Path| p.root == Root::In(first) && p.steps.is_empty();
        if sum.sinks.iter().any(|s| s.name.parts.iter().any(|x| matches!(x, Part::Of(p) if named(p))))
            || self.cx.readers.get(&f).is_some_and(|r| r.iter().any(|x| x.0 == first))
        {
            return;
        }
        if rest.is_empty() {
            return;
        }
        let tv = self.arg(st, first);
        let Some(k) = self.ptr(tv) else { return };
        // 全局对象也算（静态初始化里构造全局的字符串对象），但不能是字符串常量本身。
        let global = k.0 == Base::Abs && self.cx.img.writable(k.1 as u32) && !self.cache.literal(self.cx, k.1 as u32) && !st.mem.contains_key(&k);
        if !(matches!(k.0, Base::Stack | Base::Heap(_)) || global)
            || written.contains(&k)
            || (st.content.contains_key(&k) && !st.weak.contains(&k))
            || st.touched.contains(&k)
        {
            return;
        }
        let k_dst = k;
        // 格式串（`%s`、`%d` …）和目标缓冲一起传进去：按格式串拼（静态链接的 sprintf 一类）。
        for &l in rest {
            let Loc::Arg(k) = l else { continue };
            if k < 4 {
                continue;
            }
            let v = self.arg(st, l);
            let Some(a) = self.kval(v) else { continue };
            let Some(text) = self.cache.text(self.cx, a, 1).filter(|t| is_format(t)).or_else(|| self.cache.text(self.cx, a, 2).filter(|t| is_format(t))) else {
                continue;
            };
            let n = self.format(st, &text, ((k - 4) / 4).saturating_add(1).min(i32::from(u8::MAX)) as u8);
            Self::content_set(st, k_dst, Some(n));
            return;
        }
        let mut names: Vec<Name> = Vec::new();
        let mut unknown = 0usize;
        let mut order: Vec<bool> = Vec::new();
        for &l in rest {
            let v = self.arg(st, l);
            match v {
                V::K(a) if !self.cx.img.is_data(a) && !self.cache.literal(self.cx, a) => continue,
                V::B(..) => continue,
                _ => {}
            }
            match self.name_of(st, v) {
                Some(n) if n.useful() || n.marker().is_some() => {
                    names.push(n);
                    order.push(true);
                }
                _ => {
                    unknown += 1;
                    order.push(false);
                }
            }
        }
        if names.is_empty() {
            return;
        }
        let mut n = if names.len() == 1 && unknown == 0 {
            names.remove(0)
        } else {
            // 几样东西一起传进去：按参数的先后接（`operator+(左, 右)`、拼路径的函数都是这个次序），算不出的参数是一段空缺。
            let mut all = Name::default();
            let mut it = names.iter();
            for known in order {
                if !known {
                    all.parts.push(Part::Hole(Hole::Arg));
                } else if let Some(x) = it.next() {
                    all = all.then(x);
                }
            }
            // 最后一个有名字的参数之后的算不出的参数（长度、标志）不当成名字的一段。
            while matches!(all.parts.last(), Some(Part::Hole(Hole::Arg))) {
                all.parts.pop();
            }
            all
        };
        for p in &mut n.parts {
            if let Part::Hole(Hole::Marker(m)) = p {
                *m = m.saturating_add(1);
            }
        }
        n.built.push(f);
        Self::content_set(st, k, Some(n));
    }

    fn import(&mut self, st: &mut St, slot: u32, site: u32) {
        let Some(&(imp, label)) = self.cx.imps.get(&slot) else { return };
        let Some(imp) = imp else { return };
        let a = |s: &mut Self, st: &St, n: u8| s.arg(st, Loc::stack(i32::from(n)));
        match imp {
            Imp::Sink { arg, w, filter } => {
                let ok = match filter {
                    Filter::None => true,
                    Filter::NotCreate(n) => {
                        let v = a(self, st, n);
                        !matches!(self.kval(v), Some(1 | 2))
                    }
                    Filter::ReadMode(n) => {
                        let m = a(self, st, n);
                        !self.kval(m).and_then(|x| self.cache.text(self.cx, x, w)).is_some_and(|t| t.starts_with(['w', 'a', 'W', 'A']))
                    }
                    Filter::Flag(n, bit) => {
                        let v = a(self, st, n);
                        self.kval(v).is_none_or(|x| x & bit != 0)
                    }
                };
                let v = a(self, st, arg);
                // 名字来自输入（包装函数）时不按模式筛：模式常是按路径算出来的，这条路径上的不代表别的调用。
                if let Some(n) = self.name_of(st, v)
                    && (ok || n.has_input())
                {
                    self.use_name(n, w, vec![site], label);
                }
            }
            Imp::Copy { dst, src, .. } => {
                let s = a(self, st, src);
                let n = self.content_at(st, s);
                let d = a(self, st, dst);
                self.write_name(st, d, n);
            }
            Imp::Cat { dst, src, .. } => {
                let s = a(self, st, src);
                let n = self.content_at(st, s);
                let d = a(self, st, dst);
                let head = self.content_at(st, d);
                let joined = head.map(|h| h.then(&n.unwrap_or_else(|| Name::one(Part::Hole(Hole::Unknown)))));
                if let Some(k) = self.ptr(d) {
                    Self::content_set(st, k, joined);
                }
            }
            Imp::Format { dst, fmt, first, w } => {
                let f = a(self, st, fmt);
                let d = a(self, st, dst);
                let n = self.kval(f).and_then(|x| self.cache.text(self.cx, x, w)).map(|text| self.format(st, &text, first));
                if let Some(k) = self.ptr(d) {
                    Self::content_set(st, k, n);
                }
            }
            Imp::Combine { dst, a: x, b: y, .. } => {
                let (xa, ya) = (a(self, st, x), a(self, st, y));
                let n = match (self.content_at(st, xa), self.content_at(st, ya)) {
                    (Some(p), Some(q)) => Some(p.then(&Name::one(Part::Text("\\".into()))).then(&q)),
                    _ => None,
                };
                let d = a(self, st, dst);
                if let Some(k) = self.ptr(d) {
                    Self::content_set(st, k, n);
                }
            }
            Imp::Append { dst, b, .. } => {
                let (da, ba) = (a(self, st, dst), a(self, st, b));
                let n = match (self.content_at(st, da), self.content_at(st, ba)) {
                    (Some(p), Some(q)) => Some(p.then(&Name::one(Part::Text("\\".into()))).then(&q)),
                    _ => None,
                };
                if let Some(k) = self.ptr(da) {
                    Self::content_set(st, k, n);
                }
            }
            Imp::Module { buf } => {
                let d = a(self, st, buf);
                if let Some(k) = self.ptr(d) {
                    Self::content_set(st, k, Some(Name::one(Part::Hole(Hole::Module))));
                }
            }
            Imp::CurDir { buf } => {
                let d = a(self, st, buf);
                if let Some(k) = self.ptr(d) {
                    Self::content_set(st, k, Some(Name::one(Part::Hole(Hole::CurDir))));
                }
            }
        }
    }

    /// 格式化：`%s` 换成参数的名字，别的转换是算不出的一段。
    fn format(&mut self, st: &St, fmt: &str, first: u8) -> Name {
        let mut n = Name::default();
        let mut text = String::new();
        let mut argn = first;
        let mut it = fmt.chars().peekable();
        while let Some(c) = it.next() {
            if c != '%' {
                text.push(c);
                continue;
            }
            let mut spec = String::from("%");
            while let Some(&d) = it.peek() {
                spec.push(d);
                it.next();
                if d.is_ascii_alphabetic() && !matches!(d, 'l' | 'h' | 'I' | 'L' | 'w') {
                    break;
                }
            }
            if spec == "%%" {
                text.push('%');
                continue;
            }
            if !text.is_empty() {
                n.parts.push(Part::Text(std::mem::take(&mut text)));
            }
            let conv = spec.chars().last().unwrap_or('?');
            if spec.contains('*') {
                argn = argn.saturating_add(1);
            }
            if matches!(conv, 's' | 'S') {
                let v = self.arg(st, Loc::stack(i32::from(argn)));
                match self.content_at(st, v) {
                    Some(m) => n = n.then(&m),
                    None => n.parts.push(Part::Hole(Hole::Unknown)),
                }
            }
            let wide = matches!(conv, 'f' | 'e' | 'g' | 'E' | 'G') || spec.contains("ll") || spec.contains("I64");
            if !matches!(conv, 's' | 'S') {
                n.parts.push(Part::Hole(Hole::Format(spec)));
            }
            argn = argn.saturating_add(if wide { 2 } else { 1 });
        }
        if !text.is_empty() {
            n.parts.push(Part::Text(text));
        }
        n
    }

    /// 单块的字符串循环：复制（`mov r,[源]; mov [目标],r; 指针递增; test r,r; jnz 回去`）、找结尾（只读不写）。
    fn idiom(&mut self, st: &mut St, ip: u32) -> Option<u32> {
        let mut body = Vec::new();
        let mut at = ip;
        let jcc = loop {
            let i = self.cache.fetch(self.cx, at)?;
            match i.flow_control() {
                FlowControl::Next => body.push(i),
                FlowControl::ConditionalBranch => break i,
                _ => return None,
            }
            if body.len() > 10 {
                return None;
            }
            at = i.next_ip32();
        };
        if jcc.op0_kind() != OpKind::NearBranch32 || jcc.near_branch32() != ip || !matches!(jcc.mnemonic(), Mnemonic::Jne) {
            return None;
        }
        let mut delta: HashMap<usize, i32> = HashMap::new();
        let mut load: Option<(V, usize, u8, Register, i32)> = None; // (地址, 值寄存器, 大小, 基址寄存器, 当时的增量)
        let mut store: Option<V> = None;
        let mut tested = false;
        let with_delta = |s: &mut Self, st: &St, i: &Instruction, delta: &HashMap<usize, i32>| -> V {
            let a = s.addr(st, i);
            let mut a = a;
            for r in [i.memory_base(), i.memory_index()] {
                if let Some((x, _)) = gpr(r)
                    && let Some(d) = delta.get(&x)
                {
                    a = s.add(a, *d);
                }
            }
            a
        };
        for i in &body {
            match i.mnemonic() {
                Mnemonic::Mov | Mnemonic::Movzx | Mnemonic::Movsx
                    if i.op_count() == 2 && i.op1_kind() == OpKind::Memory && i.op0_kind() == OpKind::Register =>
                {
                    let size = i.memory_size().size() as u8;
                    if !matches!(size, 1 | 2) || load.is_some() {
                        return None;
                    }
                    let (reg, _) = gpr(i.op0_register())?;
                    let a = with_delta(self, st, i, &delta);
                    load = Some((a, reg, size, i.memory_base(), gpr(i.memory_base()).and_then(|(b, _)| delta.get(&b).copied()).unwrap_or(0)));
                }
                Mnemonic::Mov if i.op0_kind() == OpKind::Memory && i.op1_kind() == OpKind::Register => {
                    let (reg, _) = gpr(i.op1_register())?;
                    let (lr, size) = load.map(|l| (l.1, l.2))?;
                    if reg != lr || i.memory_size().size() as u8 != size || store.is_some() {
                        return None;
                    }
                    store = Some(with_delta(self, st, i, &delta));
                }
                Mnemonic::Inc | Mnemonic::Dec | Mnemonic::Add | Mnemonic::Sub if i.op0_kind() == OpKind::Register => {
                    let (r, size) = gpr(i.op0_register())?;
                    if size != 4 {
                        return None;
                    }
                    let d = match i.mnemonic() {
                        Mnemonic::Inc => 1,
                        Mnemonic::Dec => -1,
                        Mnemonic::Add if matches!(i.op1_kind(), OpKind::Immediate8to32 | OpKind::Immediate32) => i.immediate(1) as u32 as i32,
                        Mnemonic::Sub if matches!(i.op1_kind(), OpKind::Immediate8to32 | OpKind::Immediate32) => (i.immediate(1) as u32 as i32).wrapping_neg(),
                        _ => return None,
                    };
                    let entry = delta.entry(r).or_insert(0);
                    *entry = entry.wrapping_add(d);
                }
                Mnemonic::Test | Mnemonic::Cmp if i.op0_kind() == OpKind::Register => {
                    let (r, _) = gpr(i.op0_register())?;
                    let same = match i.op1_kind() {
                        OpKind::Register => gpr(i.op1_register()).is_some_and(|(x, _)| x == r),
                        OpKind::Immediate8 | OpKind::Immediate16 | OpKind::Immediate8to32 | OpKind::Immediate32 => i.immediate(1) == 0,
                        _ => false,
                    };
                    if !same || load.is_none_or(|l| l.1 != r) {
                        return None;
                    }
                    tested = true;
                }
                _ => return None,
            }
        }
        let (src, vreg, size, base, before) = load?;
        if !tested {
            return None;
        }
        match store {
            Some(dst) => {
                let n = self.content_at(st, src);
                self.write_name(st, dst, n);
                for r in delta.keys() {
                    st.r[*r] = V::Unk;
                }
            }
            None => {
                // 找结尾：基址寄存器最后指向 NUL − 读时的位移 + 每圈的步长。
                let (b, _) = gpr(base)?;
                let step = *delta.get(&b)?;
                if step != i32::from(size) {
                    return None;
                }
                let k = self.ptr(src)?;
                let start = st.r[b];
                let (_, o0) = self.ptr(start)?;
                let disp = k.1.wrapping_sub(o0).wrapping_sub(before);
                let _ = disp;
                let lead = k.1.wrapping_sub(o0);
                st.r[b] = V::End(k.0, k.1, step.wrapping_sub(lead));
                for r in delta.keys().filter(|&&r| r != b) {
                    st.r[*r] = V::Unk;
                }
            }
        }
        st.r[vreg] = V::Unk;
        Some(jcc.next_ip32())
    }

    fn step(&mut self, st: &mut St, i: &Instruction) {
        use Mnemonic as M;
        let m = i.mnemonic();
        let k0 = i.op0_kind();
        let src = |s: &mut Self, st: &St, n: u32| -> V {
            match i.op_kind(n) {
                OpKind::Register => match xmm(i.op_register(n)) {
                    Some(x) => st.x[x],
                    None => s.reg(st, i.op_register(n)),
                },
                OpKind::Immediate32 | OpKind::Immediate8to32 => V::K(i.immediate(n) as u32),
                OpKind::Immediate8 | OpKind::Immediate16 => V::K(i.immediate(n) as u32),
                OpKind::Memory => {
                    let a = s.addr(st, i);
                    s.load(st, a, i.memory_size().size().min(16) as u8)
                }
                _ => V::Unk,
            }
        };
        match m {
            M::Mov | M::Movups | M::Movdqu | M::Movaps | M::Movdqa | M::Movq | M::Movlps | M::Movlpd | M::Lddqu if i.op_count() == 2 => {
                let v = src(self, st, 1);
                match k0 {
                    OpKind::Register => {
                        let r = i.op0_register();
                        if r == Register::ESP {
                            st.r[ESP] = v;
                            if let V::P(Base::Stack, o) = v {
                                st.sync = o;
                            }
                        } else {
                            self.set(st, r, v);
                        }
                    }
                    OpKind::Memory => {
                        // 装 SEH 帧（`mov fs:[0], …`）：前面压的（安全 cookie、帧）不是参数。
                        if i.memory_segment() == Register::FS
                            && let V::P(Base::Stack, o) = st.r[ESP]
                        {
                            st.sync = o;
                        }
                        let a = self.addr(st, i);
                        let size = i.memory_size().size().min(16) as u8;
                        self.store(st, a, size, v);
                    }
                    _ => {}
                }
            }
            M::Movsd if i.op_count() == 2 && !i.has_rep_prefix() && k0 != OpKind::MemoryESEDI => {
                let v = src(self, st, 1);
                match k0 {
                    OpKind::Register => self.set(st, i.op0_register(), v),
                    OpKind::Memory => {
                        let a = self.addr(st, i);
                        self.store(st, a, 8, v);
                    }
                    _ => {}
                }
            }
            M::Lea => {
                let a = self.addr(st, i);
                if i.op0_register() == Register::ESP {
                    st.r[ESP] = a;
                    if let V::P(Base::Stack, o) = a {
                        st.sync = o;
                    }
                } else {
                    self.set(st, i.op0_register(), a);
                }
            }
            M::Push => {
                // 压被调方保存的寄存器（ebx ebp esi edi）是保存，不算把它当输入用；eax ecx edx 压出去是传参。
                let v = match gpr(i.op0_register()) {
                    Some((x, 4)) if k0 == OpKind::Register && matches!(x, 3 | 5 | 6 | 7) => st.r[x],
                    _ => src(self, st, 0),
                };
                let esp = self.add(st.r[ESP], -4);
                st.r[ESP] = esp;
                self.store(st, esp, 4, v);
                // 保存被调方寄存器（入口时的值）不是参数。
                if k0 == OpKind::Register
                    && let Some((r, 4)) = gpr(i.op0_register())
                    && matches!(r, 3 | 5 | 6 | 7)
                    && let V::P(Base::Sym(t), 0) = v
                    && self.terms[t as usize] == Path::input(Loc::Reg(r as u8))
                    && let V::P(Base::Stack, o) = esp
                {
                    st.sync = o;
                }
            }
            M::Pop => {
                let esp = st.r[ESP];
                let v = self.load(st, esp, 4);
                st.r[ESP] = self.add(esp, 4);
                if let V::P(Base::Stack, o) = st.r[ESP]
                    && o > st.sync
                {
                    st.sync = o;
                }
                match k0 {
                    OpKind::Register => self.set(st, i.op0_register(), v),
                    OpKind::Memory => {
                        let a = self.addr(st, i);
                        self.store(st, a, 4, v);
                    }
                    _ => {}
                }
            }
            M::Pushad => st.r[ESP] = self.add(st.r[ESP], -32),
            M::Popad => {
                let esp = self.add(st.r[ESP], 32);
                st.r = [V::Unk; 8];
                st.r[ESP] = esp;
            }
            M::Leave => {
                let ebp = st.r[5];
                let v = self.load(st, ebp, 4);
                st.r[ESP] = self.add(ebp, 4);
                st.r[5] = v;
                if let V::P(Base::Stack, o) = st.r[ESP] {
                    st.sync = o;
                }
            }
            M::Xchg if k0 == OpKind::Register && i.op1_kind() == OpKind::Register => {
                let (a, b) = (self.reg(st, i.op0_register()), self.reg(st, i.op1_register()));
                self.set(st, i.op0_register(), b);
                self.set(st, i.op1_register(), a);
            }
            M::Add | M::Sub | M::Inc | M::Dec | M::Xor | M::And | M::Or if k0 == OpKind::Register => {
                let r = i.op0_register();
                // `xor r, r`、`sub r, r` 是清零，不算读 r。
                let zero = matches!(m, M::Xor | M::Sub) && i.op1_kind() == OpKind::Register && i.op1_register() == r;
                let a = if zero { V::K(0) } else { self.reg(st, r) };
                let v = match m {
                    M::Inc => self.add(a, 1),
                    M::Dec => self.add(a, -1),
                    M::Add => {
                        let b = src(self, st, 1);
                        self.add2(a, b)
                    }
                    M::Sub if i.op1_kind() == OpKind::Register && i.op1_register() == r => V::K(0),
                    M::Sub => {
                        let b = src(self, st, 1);
                        self.sub2(a, b)
                    }
                    M::Xor if i.op1_kind() == OpKind::Register && i.op1_register() == r => V::K(0),
                    M::And if r == Register::ESP => a,
                    _ => {
                        let b = src(self, st, 1);
                        match (self.kval(a), self.kval(b)) {
                            (Some(x), Some(y)) => V::K(match m {
                                M::Xor => x ^ y,
                                M::And => x & y,
                                _ => x | y,
                            }),
                            _ if m == M::Or && self.kval(b) == Some(u32::MAX) => V::K(u32::MAX),
                            _ if m == M::And && self.kval(b) == Some(0) => V::K(0),
                            _ => V::Unk,
                        }
                    }
                };
                if r == Register::ESP {
                    st.r[ESP] = v;
                    if let V::P(Base::Stack, o) = v {
                        st.sync = o;
                    }
                } else {
                    self.set(st, r, v);
                }
            }
            M::Not if k0 == OpKind::Register => {
                let r = i.op0_register();
                let v = match self.reg(st, r) {
                    V::NLen(b, o, k) => V::Len(b, o, k.wrapping_sub(1)),
                    V::Len(b, o, k) => V::NLen(b, o, k.wrapping_add(1)),
                    x => self.kval(x).map_or(V::Unk, |x| V::K(!x)),
                };
                self.set(st, r, v);
            }
            M::Cmp | M::Test | M::Bt | M::Nop | M::Fnop => {}
            M::Movsb | M::Movsw | M::Movsd | M::Stosb | M::Stosw | M::Stosd | M::Scasb | M::Scasw | M::Scasd => self.string_op(st, i),
            _ => self.default(st, i),
        }
    }

    /// `rep movs` 复制、`repne scas` 找结尾、`rep stos` 填充。
    fn string_op(&mut self, st: &mut St, i: &Instruction) {
        use Mnemonic as M;
        let size: i32 = match i.mnemonic() {
            M::Movsb | M::Stosb | M::Scasb => 1,
            M::Movsw | M::Stosw | M::Scasw => 2,
            _ => 4,
        };
        let count = if i.has_rep_prefix() || i.has_repne_prefix() { self.kval(st.r[1]).map(|c| c as i32) } else { Some(1) };
        match i.mnemonic() {
            M::Movsb | M::Movsw | M::Movsd => {
                if i.has_rep_prefix() {
                    let n = self.content_at(st, st.r[6]);
                    let dst = st.r[7];
                    self.write_name(st, dst, n);
                }
                match count {
                    Some(c) => {
                        let delta = c.wrapping_mul(size);
                        st.r[6] = self.add(st.r[6], delta);
                        st.r[7] = self.add(st.r[7], delta);
                    }
                    None => {
                        st.r[6] = V::Unk;
                        st.r[7] = V::Unk;
                    }
                }
                if i.has_rep_prefix() {
                    st.r[1] = V::K(0);
                }
            }
            M::Scasb | M::Scasw | M::Scasd if i.has_repne_prefix() => {
                let start = self.ptr(st.r[7]);
                st.r[7] = match start {
                    Some((b, o)) => V::End(b, o, size),
                    None => V::Unk,
                };
                // ecx 从 −1 起每个字符（连 NUL）减 1。
                st.r[1] = match (start, self.kval(st.r[1])) {
                    (Some((b, o)), Some(u32::MAX)) => V::NLen(b, o, 2),
                    _ => V::Unk,
                };
            }
            _ => {
                st.r[7] = match count {
                    Some(c) => self.add(st.r[7], c.wrapping_mul(size)),
                    None => V::Unk,
                };
                if i.has_rep_prefix() || i.has_repne_prefix() {
                    st.r[1] = V::K(0);
                }
            }
        }
    }

    /// 别的指令：写到的寄存器、内存变成未知。
    fn default(&mut self, st: &mut St, i: &Instruction) {
        let info = self.info.info(i);
        let regs: Vec<Register> = info
            .used_registers()
            .iter()
            .filter(|r| matches!(r.access(), OpAccess::Write | OpAccess::ReadWrite | OpAccess::CondWrite | OpAccess::ReadCondWrite))
            .map(|r| r.register())
            .collect();
        let mems =
            info.used_memory().iter().any(|m| matches!(m.access(), OpAccess::Write | OpAccess::ReadWrite | OpAccess::CondWrite | OpAccess::ReadCondWrite));
        for r in regs {
            if let Some((x, _)) = gpr(r) {
                if x != ESP {
                    st.r[x] = V::Unk;
                }
            } else if let Some(x) = xmm(r) {
                st.x[x] = V::Unk;
            }
        }
        if mems && (0..i.op_count()).any(|n| i.op_kind(n) == OpKind::Memory) {
            let a = self.addr(st, i);
            let size = i.memory_size().size().clamp(1, 16) as u8;
            self.store(st, a, size, V::Unk);
        }
    }
}

/// 像 printf 的格式串：有 `%` 加转换字母（`%%` 不算）。
fn is_format(t: &str) -> bool {
    let b = t.as_bytes();
    let mut k = 0;
    while k < b.len() {
        if b[k] == b'%' {
            let mut j = k + 1;
            while j < b.len() && (b"-+ #0123456789.*lhI".contains(&b[j])) {
                j += 1;
            }
            if j < b.len() && b"sSdiuxXcfeEgGp".contains(&b[j]) {
                return true;
            }
            k = j + 1;
        } else {
            k += 1;
        }
    }
    false
}

/// 两条路径上装进同一个位置的名字合成一个：相同的开头、结尾照留，中间不一样的那段换成一段算不出的
/// （一条路径是 `右`、另一条是 `左 + 右` 时，合起来是 `…右`：左边是什么静态定不了）。
pub(crate) fn differ(a: &Name, b: &Name) -> Name {
    if a == b {
        return a.clone();
    }
    let (x, y) = (&a.parts, &b.parts);
    let head = x.iter().zip(y).take_while(|(p, q)| p == q).count();
    let rest = x.len().min(y.len()) - head;
    let tail = x.iter().rev().zip(y.iter().rev()).take(rest).take_while(|(p, q)| p == q).count();
    let mut parts: Vec<Part> = x[..head].to_vec();
    if head + tail < x.len().max(y.len()) {
        parts.push(Part::Hole(Hole::Unknown));
    }
    parts.extend_from_slice(&x[x.len() - tail..]);
    let mut built = a.built.clone();
    built.extend(b.built.iter().copied().filter(|f| !a.built.contains(f)));
    Name { parts, loose: a.loose || b.loose, built }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 路径上不一样的那段算不出：`右` 和 `左 + 右` 合成 `… + 右`；一样的照旧；完全不一样的只剩一段算不出。
    #[test]
    fn names_that_differ_by_path() {
        let lit = |a: u32| Part::Mem(a);
        let n = |p: Vec<Part>| Name { parts: p, loose: false, built: vec![1] };
        let left = Part::Of(Path::input(Loc::ECX));
        let right = n(vec![lit(0x100)]);
        let both = n(vec![left.clone(), lit(0x100)]);
        assert_eq!(differ(&right, &both).parts, [Part::Hole(Hole::Unknown), lit(0x100)]);
        assert_eq!(differ(&both, &right).parts, [Part::Hole(Hole::Unknown), lit(0x100)]);
        assert_eq!(differ(&both, &both), both);
        let other = n(vec![lit(0x200)]);
        assert_eq!(differ(&right, &other).parts, [Part::Hole(Hole::Unknown)]);
        let ab = n(vec![lit(1), lit(2), lit(3)]);
        let ac = n(vec![lit(1), lit(3)]);
        assert_eq!(differ(&ab, &ac).parts, [lit(1), Part::Hole(Hole::Unknown), lit(3)]);
    }
}
