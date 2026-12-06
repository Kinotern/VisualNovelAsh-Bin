//! 式子：执行直线的指令、归并条件。

use super::*;

/// 执行到一处时的临时寄存器。
#[derive(Debug, Clone, Default)]
pub(super) struct St {
    pub(super) regs: BTreeMap<i32, Expr>,
    pub(super) flag: Option<Expr>,
    /// 有东西没用完时发生的赋值等：接在下一个值前面。
    pub(super) float: Vec<Expr>,
    /// 寄存器是刚从哪个变量、成员拷贝来的（后置 ++）。
    pub(super) copied: Option<(i32, Ins)>,
    /// 这条语句从哪开始。
    pub(super) begin: usize,
}

impl St {
    pub(super) fn from(begin: usize) -> Self {
        Self { begin, ..Self::default() }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Loop {
    /// break 去哪、continue 去哪、外面有几层 try。
    Loop(usize, usize, usize),
    Switch(usize, usize),
}

/// 语句的周围。
#[derive(Debug, Clone)]
pub(super) struct Cx {
    /// 临时寄存器从几号起。
    pub(super) base: i32,
    pub(super) loops: Vec<Loop>,
    pub(super) tries: usize,
    /// `with` 的寄存器。
    pub(super) withs: Vec<i32>,
    /// 已经当循环开头的位置和循环末尾。
    pub(super) opened: Vec<(usize, usize)>,
}

impl Cx {
    pub(super) fn new() -> Self {
        Self { base: 1, loops: Vec::new(), tries: 0, withs: Vec::new(), opened: Vec::new() }
    }
}

/// 一段执行停在哪。
pub(super) enum End {
    /// 一条语句完了：下一条从哪开始。
    Done(usize),
    /// 没有临时值时的条件跳转。
    Cond(usize),
    Return(Expr, usize),
    Throw(Expr, usize),
    /// 到了指定的位置。
    Stop,
}

/// 条件图的一个节点。
#[derive(Debug, Clone)]
pub(super) struct Node {
    pub(super) start: usize,
    pub(super) cond: Expr,
    pub(super) yes: Dest,
    pub(super) no: Dest,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Dest {
    At(usize),
    /// 标志的值定了：真、假。
    Flag(bool),
}

/// 连着的条件：节点和跳转的位置；走到值汇合处的，那里和最后一段的标志。
pub(super) type Gathered = (Vec<(Node, usize)>, Option<(usize, Expr)>);

pub(super) type Attempt = (usize, usize, i32, Vec<i32>, Vec<i32>, usize);

pub(super) struct Flow<'a> {
    pub(super) file: &'a File<'a>,
    pub(super) object: usize,
    pub(super) ins: &'a [Ins],
    /// 每条指令预计算的寄存器读写效果（消除热点循环里的重复 Vec 分配）。
    pub(super) fx: Vec<Effect>,
    /// 指向某目标位置 `t` 的所有非 `entry` 向后跳转源下标（按源下标升序排列），将循环检测从 O(N²) 降为 O(1)。
    pub(super) back_from: HashMap<usize, Vec<usize>>,
    pub(super) live: Vec<Set>,
    /// 反过来的写法：0 不分配、1 最左边是比较的分配、2 最左边是 `!` 的写成 `!!`。
    pub(super) demorgan: std::cell::Cell<u8>,
    /// 计数的 while 写成 for。
    pub(super) pull: bool,
    /// 参数有几个。
    pub(super) args: usize,
    /// 局部变量的名字。
    pub(super) slots: Vec<String>,
    /// 试了多少步：防止试得没完。
    pub(super) fuel: std::cell::Cell<usize>,
    /// 跳到还有临时值、标志活着的地方的跳转：`?:`、值里的 `&&`、`||` 才有。
    pub(super) joins: Vec<usize>,
    /// 试过不是值里的条件的：（位置、末尾、临时寄存器从几号起、还没用完的）。
    pub(super) never: RefCell<HashSet<Attempt>>,
    /// 试过不是 `?:` 的。
    pub(super) plain: RefCell<HashSet<Attempt>>,
}

pub(super) const FUEL: usize = 400_000;

impl<'a> Flow<'a> {
    pub(super) fn new(file: &'a File<'a>, object: usize, ins: &'a [Ins], pull: bool) -> Self {
        let fx: Vec<Effect> = ins.iter().map(effects).collect();
        let mut back_from: HashMap<usize, Vec<usize>> = HashMap::new();
        for (j, x) in ins.iter().enumerate() {
            if x.op != "entry"
                && let Some(t) = target(x)
                && t < j
            {
                back_from.entry(t).or_default().push(j);
            }
        }
        let mut live = vec![Set::default(); ins.len() + 1];
        loop {
            let mut changed = false;
            for (i, x) in ins.iter().enumerate().rev() {
                let mut out = Set::default();
                let next = !matches!(x.op, "jmp" | "ret" | "throw");
                if next && let Some(s) = live.get(i + 1) {
                    out.join(s);
                }
                if let Some(s) = target(x).and_then(|t| live.get(t)) {
                    out.join(s);
                }
                let e = &fx[i];
                if let Some(r) = e.def
                    && r > 0
                {
                    out.remove(r as usize);
                }
                if e.fd {
                    out.remove(0);
                }
                for r in e.uses() {
                    if r > 0 {
                        out.add(r as usize);
                    }
                }
                if e.fu {
                    out.add(0);
                }
                if let Some(old) = live.get_mut(i)
                    && !old.same(&out)
                {
                    *old = out;
                    changed = true;
                }
            }
            if !changed {
                break;
            }
        }
        let joins = (0..ins.len())
            .filter(|&k| ins.get(k).is_some_and(|x| matches!(x.op, "jmp" | "jf" | "jnf") && target(x).and_then(|t| live.get(t)).is_some_and(|l| !l.is_empty())))
            .collect();
        let args = file.bodies.get(object).map_or(0, |b| b.args + usize::from(b.collapse >= 0));
        let most = fx.iter().filter_map(|e| e.def).map(|r| usize::try_from(-2 - r).unwrap_or(0)).max().unwrap_or(0).max(args);
        let slots = (0..most).map(slot_name).collect();
        Self {
            file,
            object,
            ins,
            fx,
            back_from,
            live,
            demorgan: std::cell::Cell::new(1),
            pull,
            args,
            slots,
            fuel: std::cell::Cell::new(FUEL),
            joins,
            never: RefCell::default(),
            plain: RefCell::default(),
        }
    }

    pub(super) fn at(&self, i: usize) -> Result<&'a Ins> {
        self.ins.get(i).context(tr!("指令越界", "instruction out of range"))
    }

    pub(super) fn is(&self, i: usize, op: &str) -> bool {
        self.ins.get(i).is_some_and(|x| x.op == op)
    }

    pub(super) fn jump_at(&self, i: usize) -> Option<usize> {
        self.ins.get(i).filter(|x| x.op == "jmp").and_then(target)
    }

    pub(super) fn flagged(&self, i: usize) -> bool {
        self.live.get(i).is_some_and(|s| s.has(0))
    }

    /// 有没有活着的临时寄存器、标志。
    pub(super) fn busy(&self, cx: &Cx, i: usize) -> bool {
        self.live.get(i).is_some_and(|s| s.iter().any(|r| r == 0 || r as i32 >= cx.base))
    }

    pub(super) fn burn(&self) -> Result<()> {
        let n = self.fuel.get();
        if (n & 0x3FF) == 0
            && let Some(t) = self.file.cancel
        {
            t.check()?;
        }
        ensure!(n > 0, "{}", tr!("试的次数太多", "too many attempts"));
        self.fuel.set(n - 1);
        Ok(())
    }

    /// 整个函数体：（从哪条指令开始，语句）。
    pub(super) fn all(&self, at: usize) -> Result<Vec<(usize, Stmt)>> {
        let len = self.ins.len();
        ensure!(
            len >= 2 && self.ins.get(len - 2).is_some_and(|x| x.op == "srv" && x.args == [Operand::Reg(0)]) && self.is(len - 1, "ret"),
            "{}",
            tr!("末尾不是 srv、ret", "does not end with srv, ret")
        );
        let cx = Cx::new();
        self.block(&cx, at, len - 2)
    }

    /// 读一个寄存器。
    pub(super) fn read(&self, cx: &Cx, st: &St, r: i32) -> Result<Expr> {
        Ok(match r {
            0 => Expr::Void,
            -1 => Expr::This,
            -2 => bail!("{}", tr!("this 代理不能单独用", "the this proxy cannot be used alone")),
            r if r < 0 => Expr::Symbol(slot_name((-3 - r) as usize)),
            r => {
                ensure!(!cx.withs.contains(&r), "{}", tr!("with 的对象不能单独用", "the with object cannot be used alone"));
                st.regs.get(&r).cloned().with_context(|| trf!("寄存器 %{r} 没有值", "register %{r} has no value"))?
            }
        })
    }

    /// 成员。
    pub(super) fn member(&self, cx: &Cx, st: &St, o: i32, name: &str) -> Result<Expr> {
        if o == -2 {
            return Ok(Expr::Symbol(name.to_owned()));
        }
        if cx.withs.last() == Some(&o) {
            return Ok(Expr::WithMember(name.to_owned()));
        }
        Ok(Expr::Member(Box::new(self.read(cx, st, o)?), name.to_owned()))
    }

    pub(super) fn konst(&self, k: &Konst) -> Result<Expr> {
        Ok(match k {
            Konst::Void => Expr::Void,
            Konst::Null => Expr::Const(Value::Null),
            Konst::Int(n) => Expr::Const(Value::Int(*n)),
            Konst::Real(b) => Expr::Const(Value::Real(f64::from_bits(*b))),
            Konst::Str(s) => Expr::Const(Value::Str(s.clone())),
            Konst::Octet(b) => Expr::Const(Value::Octet(b.clone())),
            Konst::Object(i) => {
                let base = self.file.body(*i)?;
                ensure!(matches!(base.kind, 1 | 2), "{}", trf!("常量 {} 不是函数", "constant {} is not a function", self.file.label(*i)));
                ensure!(*i != self.object, "{}", tr!("函数里有自己", "a function contains itself"));
                // 先放个空壳，整个函数核对完再填。
                let name = (base.kind == 1).then(|| base.name.clone());
                Expr::Func(Box::new(Function { name, params: Vec::new(), rest: None, body: Vec::new(), object: Some(*i) }))
            }
        })
    }

    /// 读一个寄存器；刚 `++` 过的变量是 `++a`。
    pub(super) fn take(&self, cx: &Cx, st: &mut St, r: i32) -> Result<Expr> {
        let v = self.read(cx, st, r)?;
        if r < -2
            && let Some(Expr::Unary(op @ (Unary::PostInc | Unary::PostDec), x)) = st.float.last()
            && **x == v
        {
            let op = if *op == Unary::PostInc { Unary::Inc } else { Unary::Dec };
            st.float.pop();
            return Ok(Expr::Unary(op, Box::new(v)));
        }
        // 刚赋给别处的变量：赋值的值。
        if r < 0
            && let Some(Expr::Assign(None, _, x)) = st.float.last()
            && **x == v
            && let Some(e) = st.float.pop()
        {
            return Ok(e);
        }
        Ok(v)
    }

    /// 写一个值；前面悬着的先接上（`++` 变量等到读它的时候）。
    pub(super) fn write(&self, st: &mut St, r: i32, mut e: Expr) {
        // 存着一个值又给它原来的地方赋值：可能是 `<->`。
        let waits = |e: &Expr| steps(e) || matches!(e, Expr::Assign(None, a, _) if st.regs.values().any(|v| v == a.as_ref()));
        if st.float.iter().all(waits) {
            st.regs.insert(r, e);
            return;
        }
        for f in std::mem::take(&mut st.float).into_iter().rev() {
            e = Expr::Comma(Box::new(f), Box::new(e));
        }
        st.regs.insert(r, e);
    }

    /// 变量的读取、后置 ++ 等要看上一条。
    pub(super) fn args_of(&self, cx: &Cx, st: &St, a: &CallArgs) -> Result<Args> {
        Ok(match a {
            CallArgs::Omit => Args::Omit,
            CallArgs::List(l) => {
                Args::List(l.iter().map(|r| Ok(Arg::Plain(if *r == 0 { None } else { Some(self.read(cx, st, *r)?) }))).collect::<Result<_>>()?)
            }
            CallArgs::Expand(l) => Args::List(
                l.iter()
                    .map(|(k, r)| {
                        Ok(match k {
                            0 => Arg::Plain(if *r == 0 { None } else { Some(self.read(cx, st, *r)?) }),
                            1 => Arg::Expand(Some(self.read(cx, st, *r)?)),
                            2 => Arg::Expand(None),
                            k => bail!("{}", trf!("未知的实参类型 {k}", "unknown argument type {k}")),
                        })
                    })
                    .collect::<Result<_>>()?,
            ),
        })
    }

    /// 执行一条（不是跳转的）。返回没有结果的效果。
    pub(super) fn step(&self, cx: &Cx, st: &mut St, i: usize) -> Result<Option<Expr>> {
        let x = self.at(i)?;
        let reg = |n: usize| -> Result<i32> {
            match x.args.get(n) {
                Some(Operand::Reg(r)) => Ok(*r),
                _ => bail!("{}", tr!("操作数不是寄存器", "operand is not a register")),
            }
        };
        let name = |n: usize| -> Result<&'a str> {
            match x.args.get(n) {
                Some(Operand::Const(Konst::Str(s))) => Ok(s.as_str()),
                _ => bail!("{}", tr!("成员名不是字串", "member name is not a string")),
            }
        };
        let last = st.copied.take();
        let assign = |op: Option<Binary>, l: Expr, r: Expr| Expr::Assign(op, Box::new(l), Box::new(r));
        let un = |op: Unary, e: Expr| Expr::Unary(op, Box::new(e));
        // 赋值的值后面还用：那个寄存器换成整个赋值。
        let keep = |st: &mut St, r: i32, e: Expr| -> Option<Expr> {
            let e = swap(e);
            if r > 0 && self.live.get(i + 1).is_some_and(|s| s.has(r as usize)) {
                st.regs.insert(r, e);
                None
            } else {
                Some(e)
            }
        };
        // 结果放进寄存器 0 是不要结果。
        let put = |flow: &Self, st: &mut St, r: i32, e: Expr| -> Option<Expr> {
            if r == 0 {
                return Some(e);
            }
            flow.write(st, r, e);
            // 没人用的：单独一条语句。
            if flow.live.get(i + 1).is_some_and(|s| s.has(r as usize)) { None } else { st.regs.remove(&r) }
        };
        Ok(match x.op {
            "const" => {
                let Some(Operand::Const(k)) = x.args.get(1) else { bail!("{}", tr!("const 没有常量", "const without a constant")) };
                let e = self.konst(k)?;
                put(self, st, reg(0)?, e)
            }
            "cl" => {
                let r = reg(0)?;
                ensure!(r < -2, "{}", tr!("cl 的不是变量", "cl of a non-variable"));
                // 声明；式子里不会有。
                Some(Expr::Assign(None, Box::new(Expr::Symbol(slot_name((-3 - r) as usize))), Box::new(Expr::Super)))
            }
            "cp" => {
                let (d, s) = (reg(0)?, reg(1)?);
                let v = self.take(cx, st, s)?;
                if d > 0 {
                    let r = put(self, st, d, v);
                    if s < -2 {
                        st.copied = Some((d, x.clone()));
                    }
                    r
                } else {
                    ensure!(d < -2, "{}", tr!("不能赋值给这个寄存器", "cannot assign to this register"));
                    let v = self.lead(st, v);
                    let e = assign(None, Expr::Symbol(slot_name((-3 - d) as usize)), v);
                    keep(st, s, e)
                }
            }
            "tt" | "tf" => {
                let v = self.take(cx, st, reg(0)?)?;
                let v = self.lead(st, v);
                st.flag = Some(if x.op == "tt" { v } else { un(Unary::Not, v) });
                None
            }
            "ceq" | "cdeq" | "clt" | "cgt" => {
                let (a, b) = (self.take(cx, st, reg(0)?)?, self.take(cx, st, reg(1)?)?);
                let op = match x.op {
                    "ceq" => Binary::Eq,
                    "cdeq" => Binary::DiscEq,
                    "clt" => Binary::Lt,
                    _ => Binary::Gt,
                };
                let b = self.lead(st, b);
                st.flag = Some(Expr::Binary(op, Box::new(a), Box::new(b)));
                None
            }
            "nf" => {
                let f = st.flag.take().context(tr!("没有标志", "no flag"))?;
                st.flag = Some(match f {
                    // 编译器只在这样写时才生成。
                    f @ Expr::Unary(Unary::Not, _) => self.not(f),
                    f => self.negate(f),
                });
                None
            }
            "setf" | "setnf" => {
                let f = st.flag.take().context(tr!("没有标志", "no flag"))?;
                let f = if x.op == "setf" { f } else { self.negate(f) };
                put(self, st, reg(0)?, f)
            }
            "lnot" | "bnot" | "typeof" | "eval" | "eexp" | "asc" | "chr" | "num" | "chs" | "inv" | "chkinv" | "int" | "real" | "str" => {
                let op = match x.op {
                    "lnot" => Unary::Not,
                    "bnot" => Unary::BitNot,
                    "typeof" => Unary::Typeof,
                    "eval" | "eexp" => Unary::Eval,
                    "asc" => Unary::Asc,
                    "chr" => Unary::Chr,
                    "num" => Unary::Plus,
                    "chs" => Unary::Minus,
                    "inv" => Unary::Invalidate,
                    "chkinv" => Unary::Isvalid,
                    "int" => Unary::Int,
                    "real" => Unary::Real,
                    _ => Unary::Str,
                };
                let r = reg(0)?;
                ensure!(r > 0, "{}", tr!("一元运算的不是临时寄存器", "unary operation on a non-temporary"));
                let v = self.read(cx, st, r)?;
                st.regs.remove(&r);
                put(self, st, r, un(op, v))
            }
            "inc" | "dec" => {
                let r = reg(0)?;
                ensure!(r < -2, "{}", tr!("++ 的不是变量", "++ of a non-variable"));
                let v = Expr::Symbol(slot_name((-3 - r) as usize));
                // 刚拷贝出来又加：后置。
                if let Some((t, c)) = last
                    && c.op == "cp"
                    && c.args.get(1) == Some(&Operand::Reg(r))
                    && st.regs.contains_key(&t)
                {
                    let op = if x.op == "inc" { Unary::PostInc } else { Unary::PostDec };
                    st.regs.insert(t, un(op, v));
                    return Ok(None);
                }
                Some(un(if x.op == "inc" { Unary::PostInc } else { Unary::PostDec }, v))
            }
            "gpd" | "gpds" => {
                let e = self.member(cx, st, reg(1)?, name(2)?)?;
                let e = if x.op == "gpds" { un(Unary::IgnoreProp, e) } else { e };
                let d = reg(0)?;
                let r = put(self, st, d, e);
                if x.op == "gpd" && r.is_none() {
                    st.copied = Some((d, x.clone()));
                }
                r
            }
            "gpi" | "gpis" => {
                let e = Expr::Index(Box::new(self.read(cx, st, reg(1)?)?), Box::new(self.take(cx, st, reg(2)?)?));
                let e = if x.op == "gpis" { un(Unary::IgnoreProp, e) } else { e };
                let d = reg(0)?;
                let keep_key = [reg(1)?, reg(2)?].iter().all(|k| *k != d);
                let r = put(self, st, d, e);
                if x.op == "gpi" && r.is_none() && keep_key {
                    st.copied = Some((d, x.clone()));
                }
                r
            }
            "getp" => {
                let e = un(Unary::PropAccess, self.read(cx, st, reg(1)?)?);
                let d = reg(0)?;
                let r = put(self, st, d, e);
                if r.is_none() {
                    st.copied = Some((d, x.clone()));
                }
                r
            }
            "spd" | "spde" | "spds" => {
                let (o, v) = (reg(0)?, reg(2)?);
                ensure!((x.op != "spd") || o == -2, "{}", tr!("spd 的对象不是 this 代理", "spd on another object"));
                ensure!((x.op != "spde") || o != -2, "{}", tr!("spde 的对象是 this 代理", "spde on the this proxy"));
                let l = self.member(cx, st, o, name(1)?)?;
                let l = if x.op == "spds" { un(Unary::IgnoreProp, l) } else { l };
                let value = self.read(cx, st, v)?;
                let value = self.lead(st, value);
                keep(st, v, assign(None, l, value))
            }
            "spie" | "spis" => {
                let (o, k, v) = (reg(0)?, reg(1)?, reg(2)?);
                let l = Expr::Index(Box::new(self.read(cx, st, o)?), Box::new(self.take(cx, st, k)?));
                let l = if x.op == "spis" { un(Unary::IgnoreProp, l) } else { l };
                let value = self.read(cx, st, v)?;
                let value = self.lead(st, value);
                keep(st, v, assign(None, l, value))
            }
            "setp" => {
                let (o, v) = (reg(0)?, reg(1)?);
                let l = un(Unary::PropAccess, self.read(cx, st, o)?);
                let value = self.read(cx, st, v)?;
                let value = self.lead(st, value);
                keep(st, v, assign(None, l, value))
            }
            "incpd" | "decpd" | "incpi" | "decpi" | "incp" | "decp" => {
                let l = match x.op {
                    "incpd" | "decpd" => self.member(cx, st, reg(1)?, name(2)?)?,
                    "incpi" | "decpi" => Expr::Index(Box::new(self.read(cx, st, reg(1)?)?), Box::new(self.read(cx, st, reg(2)?)?)),
                    _ => un(Unary::PropAccess, self.read(cx, st, reg(1)?)?),
                };
                let d = reg(0)?;
                let up = x.op.starts_with("inc");
                if d == 0
                    && let Some((t, c)) = last
                    && c.op != "cp"
                    && c.args.get(1..) == x.args.get(1..)
                    && st.regs.contains_key(&t)
                {
                    st.regs.insert(t, un(if up { Unary::PostInc } else { Unary::PostDec }, l));
                    return Ok(None);
                }
                if d == 0 {
                    return Ok(Some(un(if up { Unary::PostInc } else { Unary::PostDec }, l)));
                }
                put(self, st, d, un(if up { Unary::Inc } else { Unary::Dec }, l))
            }
            "typeofd" | "deld" => {
                let l = self.member(cx, st, reg(1)?, name(2)?)?;
                put(self, st, reg(0)?, un(if x.op == "typeofd" { Unary::Typeof } else { Unary::Delete }, l))
            }
            "typeofi" | "deli" => {
                let l = Expr::Index(Box::new(self.read(cx, st, reg(1)?)?), Box::new(self.read(cx, st, reg(2)?)?));
                put(self, st, reg(0)?, un(if x.op == "typeofi" { Unary::Typeof } else { Unary::Delete }, l))
            }
            "chkins" | "chgthis" => {
                let (a, b) = (reg(0)?, reg(1)?);
                ensure!(a > 0, "{}", tr!("左边不是临时寄存器", "left side is not a temporary"));
                let (va, vb) = (self.read(cx, st, a)?, self.take(cx, st, b)?);
                let op = if x.op == "chkins" { Binary::Instanceof } else { Binary::Incontextof };
                put(self, st, a, Expr::Binary(op, Box::new(va), Box::new(vb)))
            }
            "call" | "new" | "calld" | "calli" => {
                let Some(Operand::Args(list)) = x.args.last() else { bail!("{}", tr!("没有实参", "no arguments")) };
                let mut args = self.args_of(cx, st, list)?;
                if let Args::List(l) = &mut args
                    && let Some(Arg::Plain(Some(e)) | Arg::Expand(Some(e))) = l.last_mut()
                    && !st.float.is_empty()
                {
                    *e = self.lead(st, e.clone());
                }
                let c = match x.op {
                    "calld" => self.member(cx, st, reg(1)?, name(2)?)?,
                    "calli" => Expr::Index(Box::new(self.read(cx, st, reg(1)?)?), Box::new(self.read(cx, st, reg(2)?)?)),
                    _ => self.read(cx, st, reg(1)?)?,
                };
                let e = if x.op == "new" { Expr::New(Box::new(c), args) } else { Expr::Call(Box::new(c), args) };
                put(self, st, reg(0)?, e)
            }
            "global" => {
                let r = reg(0)?;
                put(self, st, r, Expr::Global)
            }
            "debugger" | "regmember" | "addci" | "nop" | "ret" | "extry" | "entry" | "jmp" | "jf" | "jnf" | "srv" | "throw" => {
                bail!("{}", trf!("式子里不会有 {}", "{} inside an expression", x.op))
            }
            op => {
                let Some(a) = ARITH.iter().find(|a| [a.1, a.2, a.3, a.4].contains(&op)) else {
                    bail!("{}", trf!("指令 {op} 编译器不会生成", "instruction {op} is not generated by the compiler"));
                };
                if op == a.1 {
                    let (d, s) = (reg(0)?, reg(1)?);
                    let v = self.read(cx, st, s)?;
                    if d < -2 {
                        let v = self.lead(st, v);
                        return Ok(Some(assign(Some(a.0), Expr::Symbol(slot_name((-3 - d) as usize)), v)));
                    }
                    let l = self.read(cx, st, d)?;
                    ensure!(!matches!(a.0, Binary::Or | Binary::And), "{}", tr!("lor、land 的左边不是变量", "lor or land on a temporary"));
                    st.regs.remove(&d);
                    let v = self.lead(st, v);
                    return Ok(put(self, st, d, Expr::Binary(a.0, Box::new(l), Box::new(v))));
                }
                let (l, v) = if op == a.2 {
                    (self.member(cx, st, reg(1)?, name(2)?)?, reg(3)?)
                } else if op == a.3 {
                    (Expr::Index(Box::new(self.read(cx, st, reg(1)?)?), Box::new(self.read(cx, st, reg(2)?)?)), reg(3)?)
                } else {
                    (un(Unary::PropAccess, self.read(cx, st, reg(1)?)?), reg(2)?)
                };
                let v = self.read(cx, st, v)?;
                put(self, st, reg(0)?, assign(Some(a.0), l, v))
            }
        })
    }

    /// 把悬着的接在一个操作数前面。
    pub(super) fn lead(&self, st: &mut St, mut e: Expr) -> Expr {
        for f in std::mem::take(&mut st.float).into_iter().rev() {
            e = Expr::Comma(Box::new(f), Box::new(e));
        }
        e
    }

    /// 数组、字典、正则：一次执行完。返回下一条。
    pub(super) fn literal(&self, cx: &Cx, st: &mut St, i: usize) -> Result<Option<usize>> {
        let (Some(a), Some(b)) = (self.ins.get(i), self.ins.get(i + 1)) else { return Ok(None) };
        let ("global", [Operand::Reg(f)]) = (a.op, a.args.as_slice()) else { return Ok(None) };
        let f = *f;
        let ("gpd", [Operand::Reg(g), Operand::Reg(o), Operand::Const(Konst::Str(class))]) = (b.op, b.args.as_slice()) else { return Ok(None) };
        if *g != f + 1 || *o != f {
            return Ok(None);
        }
        let made = |n: usize| {
            self.ins.get(n).is_some_and(|x| x.op == "new" && x.args == [Operand::Reg(f), Operand::Reg(f + 1), Operand::Args(CallArgs::List(Vec::new()))])
        };
        match class.as_str() {
            "RegExp" => {
                let Some(c) = self.ins.get(i + 2) else { return Ok(None) };
                let ("const", [Operand::Reg(r), Operand::Const(Konst::Str(p))]) = (c.op, c.args.as_slice()) else { return Ok(None) };
                let call = self.ins.get(i + 4).is_some_and(|x| {
                    x.op == "calld"
                        && x.args
                            == [Operand::Reg(0), Operand::Reg(f), Operand::Const(Konst::Str("_compile".into())), Operand::Args(CallArgs::List(vec![f + 2]))]
                });
                if *r != f + 2 || !made(i + 3) || !call {
                    return Ok(None);
                }
                let (flags, pattern) =
                    p.strip_prefix("//").and_then(|p| p.split_once('/')).context(tr!("未知的正则表达式写法", "unknown regular expression form"))?;
                self.write(st, f, Expr::RegExp { pattern: pattern.to_owned(), flags: flags.to_owned() });
                Ok(Some(i + 5))
            }
            "Array" => {
                if !made(i + 2) || self.ins.get(i + 3).is_none_or(|x| x.op != "const" || x.args != [Operand::Reg(f + 1), Operand::Const(Konst::Int(0))]) {
                    return Ok(None);
                }
                let mut list = Vec::new();
                let mut at = i + 4;
                // 每一项：值、spis、inc。
                let inner = Cx { base: f + 2, ..cx.clone() };
                loop {
                    let add = |n: usize| match self.ins.get(n) {
                        Some(x) if x.op == "spis" => match x.args.as_slice() {
                            [Operand::Reg(o), Operand::Reg(k), Operand::Reg(v)] if *o == f && *k == f + 1 => Some(*v),
                            _ => None,
                        },
                        _ => None,
                    };
                    let Some(end) = self.element(&inner, st, at, f, add)? else { break };
                    let (next, item) = end;
                    ensure!(
                        self.ins.get(next).is_some_and(|x| x.op == "inc" && x.args == [Operand::Reg(f + 1)]),
                        "{}",
                        tr!("未知的数组写法", "unknown array form")
                    );
                    list.push(if item == Expr::Void { None } else { Some(item) });
                    at = next + 1;
                }
                if let Some(x) = list.last_mut()
                    && x.is_none()
                {
                    *x = Some(Expr::Void);
                }
                self.write(st, f, Expr::Array(list));
                Ok(Some(at))
            }
            "Dictionary" => {
                if !made(i + 2) {
                    return Ok(None);
                }
                let mut list = Vec::new();
                let mut at = i + 3;
                let inner = Cx { base: f + 1, ..cx.clone() };
                loop {
                    let mut key = None;
                    let add = |n: usize| match self.ins.get(n) {
                        Some(x) if x.op == "spis" => match x.args.as_slice() {
                            [Operand::Reg(o), Operand::Reg(_), Operand::Reg(v)] if *o == f => Some(*v),
                            _ => None,
                        },
                        _ => None,
                    };
                    let mut s = st.clone();
                    s.float.clear();
                    let Some((next, v)) = self.element_with(&inner, &mut s, at, f, add, |st, n| {
                        if let Some(Operand::Reg(k)) = self.ins.get(n).and_then(|x| x.args.get(1)) {
                            key = self.read(&inner, st, *k).ok();
                        }
                    })?
                    else {
                        break;
                    };
                    list.push((key.context(tr!("未知的字典写法", "unknown dictionary form"))?, v));
                    at = next;
                }
                self.write(st, f, Expr::Dict(list));
                Ok(Some(at))
            }
            _ => Ok(None),
        }
    }

    pub(super) fn element(&self, cx: &Cx, st: &mut St, at: usize, f: i32, add: impl Fn(usize) -> Option<i32>) -> Result<Option<(usize, Expr)>> {
        let mut s = st.clone();
        s.float.clear();
        self.element_with(cx, &mut s, at, f, add, |_, _| {})
    }

    /// 数组、字典的一项：值算到 spis 为止。不是下一项的是 None。
    pub(super) fn element_with(
        &self, cx: &Cx, st: &mut St, at: usize, f: i32, add: impl Fn(usize) -> Option<i32>, mut at_add: impl FnMut(&St, usize),
    ) -> Result<Option<(usize, Expr)>> {
        let mut i = at;
        // 元素里的东西不看语句边界：f 还活着。
        loop {
            self.burn()?;
            if let Some(v) = add(i) {
                at_add(st, i);
                let e = self.read(cx, st, v)?;
                let e = self.lead(st, e);
                return Ok(Some((i + 1, e)));
            }
            // 用到、改掉 f 的不是元素。
            let Ok(x) = self.at(i) else { return Ok(None) };
            let Some(e) = self.fx.get(i) else { return Ok(None) };
            if e.uses_contains(f) || e.def == Some(f) || matches!(x.op, "ret" | "srv" | "throw" | "entry" | "extry") {
                return Ok(None);
            }
            match self.advance(cx, st, i, self.ins.len(), true) {
                Ok(Some(n)) => i = n,
                Ok(None) | Err(_) => return Ok(None),
            }
        }
    }

    /// 执行一步（包括值里的条件、数组等）。`value`：效果接到后面的值上。None 是跳转做不成值。
    pub(super) fn advance(&self, cx: &Cx, st: &mut St, i: usize, stop: usize, value: bool) -> Result<Option<usize>> {
        self.burn()?;
        let x = self.at(i)?;
        if x.op == "jf" || x.op == "jnf" {
            return self.branch(cx, st, i, stop);
        }
        if x.op == "global"
            && let Some(n) = self.literal(cx, st, i)?
        {
            return Ok(Some(n));
        }
        if let Some(e) = self.step(cx, st, i)? {
            if value {
                st.float.push(e);
            } else {
                bail!("{}", tr!("值里有语句", "a statement inside a value"));
            }
        }
        self.drop_dead(st, i + 1);
        Ok(Some(i + 1))
    }

    /// 不再用的寄存器去掉。
    pub(super) fn drop_dead(&self, st: &mut St, i: usize) {
        if let Some(l) = self.live.get(i) {
            st.regs.retain(|r, _| l.has(*r as usize));
        }
    }

    /// `from..=to` 里写的最小的临时寄存器。
    pub(super) fn low(&self, from: usize, to: usize) -> Option<i32> {
        self.fx.get(from..=to).unwrap_or_default().iter().filter_map(|e| e.def).filter(|&r| r > 0).min()
    }

    /// 一直算到 `stop`：算出值。
    pub(super) fn value(&self, cx: &Cx, st: &mut St, mut i: usize, stop: usize) -> Result<()> {
        while i != stop {
            ensure!(i < stop, "{}", tr!("式子越过了末尾", "expression runs past its end"));
            i = self.advance(cx, st, i, stop, true)?.context(tr!("跳转做不成值", "a jump is not part of a value"))?;
        }
        Ok(())
    }

    pub(super) fn not(&self, e: Expr) -> Expr {
        Expr::Unary(Unary::Not, Box::new(e))
    }

    /// 反过来。
    pub(super) fn negate(&self, e: Expr) -> Expr {
        match e {
            Expr::Binary(op, a, b) => {
                let swap = match op {
                    Binary::Eq => Some(Binary::Ne),
                    Binary::Ne => Some(Binary::Eq),
                    Binary::DiscEq => Some(Binary::DiscNe),
                    Binary::DiscNe => Some(Binary::DiscEq),
                    Binary::Lt => Some(Binary::Ge),
                    Binary::Ge => Some(Binary::Lt),
                    Binary::Gt => Some(Binary::Le),
                    Binary::Le => Some(Binary::Gt),
                    _ => None,
                };
                if let Some(op) = swap {
                    return Expr::Binary(op, a, b);
                }
                let flips = |e: &Expr| matches!(e, Expr::Unary(Unary::Not, _)) || is_compare(e) || matches!(e, Expr::Binary(Binary::And | Binary::Or, ..));
                let mode = self.demorgan.get();
                if matches!(op, Binary::And | Binary::Or) && mode > 0 && leftmost(&a, mode == 2) && flips(&b) {
                    let other = if op == Binary::And { Binary::Or } else { Binary::And };
                    let a = match *a {
                        a @ Expr::Unary(Unary::Not, _) => self.not(a),
                        a => self.negate(a),
                    };
                    return Expr::Binary(other, Box::new(a), Box::new(self.negate(*b)));
                }
                self.not(Expr::Binary(op, a, b))
            }
            Expr::Unary(Unary::Not, a) => *a,
            e => self.not(e),
        }
    }

    /// 两个去处是不是同一个（跳到跳转上的接着跳）。
    pub(super) fn same(&self, a: Dest, b: Dest) -> bool {
        match (a, b) {
            (Dest::At(x), Dest::At(y)) => x == y || thread(self.ins, "jmp", x) == thread(self.ins, "jmp", y),
            _ => a == b,
        }
    }

    /// 归并条件图，最后剩一个节点。
    pub(super) fn reduce(&self, mut nodes: Vec<Node>) -> Option<Node> {
        while nodes.len() > 1 {
            let mut done = false;
            for k in 0..nodes.len() - 1 {
                let (Some(x), Some(y)) = (nodes.get(k).cloned(), nodes.get(k + 1).cloned()) else { break };
                let here = Dest::At(y.start);
                let others = nodes.iter().enumerate().filter(|(n, m)| *n != k && (m.yes == here || m.no == here)).count();
                if others > 0 {
                    continue;
                }
                let merged = if x.yes == here && self.same(x.no, y.no) {
                    Some((Binary::And, x.cond.clone(), y.yes, y.no))
                } else if x.no == here && self.same(x.yes, y.yes) {
                    Some((Binary::Or, x.cond.clone(), y.yes, y.no))
                } else if x.yes == here && self.same(x.no, y.yes) {
                    Some((Binary::Or, self.negate(x.cond.clone()), y.yes, y.no))
                } else if x.no == here && self.same(x.yes, y.no) {
                    Some((Binary::And, self.negate(x.cond.clone()), y.yes, y.no))
                } else {
                    None
                };
                if let Some((op, cond, yes, no)) = merged {
                    let n = Node { start: x.start, cond: Expr::Binary(op, Box::new(cond), Box::new(y.cond)), yes, no };
                    nodes.splice(k..k + 2, [n]);
                    done = true;
                    break;
                }
            }
            if !done {
                return None;
            }
        }
        nodes.pop()
    }

    pub(super) fn node_of(&self, start: usize, cond: Expr, k: usize) -> Result<Node> {
        let x = self.at(k)?;
        let t = target(x).context(tr!("跳转没有目标", "jump without a target"))?;
        let to = if self.flagged(t) { Dest::Flag(x.op == "jf") } else { Dest::At(t) };
        let next = Dest::At(k + 1);
        Ok(if x.op == "jf" { Node { start, cond, yes: to, no: next } } else { Node { start, cond, yes: next, no: to } })
    }

    /// 从条件跳转 `k` 起连着的条件。返回节点（末尾的跳转位置）；走到值汇合处的一并给出那里。
    pub(super) fn gather(&self, cx: &Cx, st: &St, k: usize, stop: usize) -> Result<Gathered> {
        let flag = st.flag.clone().context(tr!("没有标志", "no flag"))?;
        let first = self.node_of(k, flag, k)?;
        let mut join = target(self.at(k)?).filter(|t| self.flagged(*t));
        let mut nodes = vec![(first, k)];
        let mut base = st.clone();
        base.flag = None;
        let pending: Vec<i32> = base.regs.keys().copied().collect();
        let mut prior = self.low(st.begin, k);
        'outer: while let Some((_, last)) = nodes.last() {
            let start = last + 1;
            let mut s = base.clone();
            let mut i = start;
            loop {
                self.burn()?;
                if Some(i) == join {
                    if let Some(f) = s.flag.take() {
                        return Ok((nodes, Some((i, f))));
                    }
                    break 'outer;
                }
                if i >= stop {
                    break 'outer;
                }
                let x = self.at(i)?;
                if x.op == "jf" || x.op == "jnf" {
                    let t = target(x).context(tr!("跳转没有目标", "jump without a target"))?;
                    let live = self.flagged(t);
                    // 里面自成一段的 `&&`、`||`、`?:`：前面的不能跳到它中间。
                    let limit = nodes
                        .iter()
                        .filter_map(|(_, n)| self.at(*n).ok().and_then(target))
                        .chain(join)
                        .filter(|p| *p > i)
                        .map(|p| p - 1)
                        .min()
                        .unwrap_or(stop)
                        .min(join.unwrap_or(stop));
                    if t > i
                        && t <= limit
                        && let Some(n) = self.branch(cx, &mut s, i, limit)?
                    {
                        i = n;
                        continue;
                    }
                    // 标志的 `?:` 正好在同一处汇合。
                    if let Some(j) = join
                        && j == limit + 1
                        && !live
                        && t < j
                        && let Some(n) = self.ternary(cx, &mut s, i, j)?
                    {
                        i = n;
                        continue;
                    }
                    if s.regs.keys().copied().collect::<Vec<_>>() != pending || !s.float.is_empty() {
                        break 'outer;
                    }
                    let Some(f) = s.flag.clone() else { break 'outer };
                    // 临时寄存器从头用起的不是同一个条件。
                    let low = self.low(start, i);
                    if let (Some(p), Some(l)) = (prior, low)
                        && l <= p
                    {
                        break 'outer;
                    }
                    prior = prior.or(low);
                    if live && join.is_none() {
                        join = Some(t);
                    }
                    nodes.push((self.node_of(start, f, i)?, i));
                    continue 'outer;
                }
                if matches!(x.op, "jmp" | "srv" | "ret" | "throw" | "entry" | "extry" | "debugger") {
                    break 'outer;
                }
                let before = s.float.len();
                match self.advance(cx, &mut s, i, stop, true) {
                    Ok(Some(n)) => {
                        // 没有东西没用完时的效果：是语句，条件到此为止（`++` 变量的可能是条件里的）。
                        if s.float.len() > before && !self.busy(cx, n) && !s.float.last().is_some_and(steps) {
                            break 'outer;
                        }
                        i = n;
                    }
                    _ => break 'outer,
                }
            }
        }
        Ok((nodes, None))
    }

    /// 值里的条件跳转：`&&`、`||` 的值、`?:`。返回接着执行的位置；不是值里的是 None。
    pub(super) fn branch(&self, cx: &Cx, st: &mut St, k: usize, stop: usize) -> Result<Option<usize>> {
        // 后面没有汇合处的不是。
        let n = self.joins.partition_point(|j| *j < k);
        if self.joins.get(n).is_none_or(|j| *j >= stop) {
            return Ok(None);
        }
        let key: Attempt = (k, stop, cx.base, st.regs.keys().copied().collect(), cx.withs.clone(), st.begin);
        if self.never.borrow().contains(&key) {
            return Ok(None);
        }
        let r = self.branch_inner(cx, st, k, stop);
        if !matches!(r, Ok(Some(_))) {
            self.never.borrow_mut().insert(key);
        }
        r
    }

    pub(super) fn branch_inner(&self, cx: &Cx, st: &mut St, k: usize, stop: usize) -> Result<Option<usize>> {
        let (nodes, end) = self.gather(cx, st, k, stop)?;
        if let Some((join, last)) = end {
            let start = nodes.last().map_or(k, |n| n.1) + 1;
            let mut list: Vec<Node> = nodes.iter().map(|n| n.0.clone()).collect();
            list.push(Node { start, cond: last, yes: Dest::Flag(true), no: Dest::Flag(false) });
            if let Some(n) = self.reduce(list)
                && n.yes == Dest::Flag(true)
                && n.no == Dest::Flag(false)
            {
                st.flag = Some(n.cond);
                return Ok(Some(join));
            }
        }
        self.ternary(cx, st, k, stop)
    }

    /// 前 `m` 个节点归并成的条件：成立去 `b`，不成立去哪。
    pub(super) fn condition(&self, nodes: &[(Node, usize)]) -> Vec<(Expr, usize, usize)> {
        let mut out: Vec<(Expr, usize, usize)> = Vec::new();
        let Some(b) = nodes.last().map(|n| n.1 + 1) else { return out };
        let old = self.demorgan.get();
        for mode in modes(old) {
            self.demorgan.set(mode);
            let Some(n) = self.reduce(nodes.iter().map(|n| n.0.clone()).collect()) else { break };
            let (Dest::At(y), Dest::At(e)) = (n.yes, n.no) else { break };
            // 先是正好到后面的，再是后面一条是跳转、接着跳了的。
            for exact in [true, false] {
                let here = |x: usize| if exact { x == b } else { self.same(Dest::At(x), Dest::At(b)) };
                if here(y) {
                    out.push((n.cond.clone(), b, e));
                }
                if here(e) {
                    out.push((self.negate(n.cond.clone()), b, y));
                }
            }
        }
        self.demorgan.set(old);
        let mut seen: Vec<(Expr, usize, usize)> = Vec::new();
        for x in out {
            if !seen.contains(&x) {
                seen.push(x);
            }
        }
        seen
    }

    /// 前面从多到少的节点归并成的条件：编回去匹配的在前。
    pub(super) fn conditions(&self, cx: &Cx, nodes: &[(Node, usize)], begin: Option<usize>) -> Vec<(Expr, usize, usize)> {
        let (mut good, mut other) = (Vec::new(), Vec::new());
        for m in (1..=nodes.len()).rev() {
            let part = nodes.get(..m).unwrap_or_default();
            for c in self.condition(part) {
                let k = c.1 - 1;
                if begin.is_some_and(|b| self.agrees(cx, Piece::Cond(&c.0), b, k)) {
                    good.push(c);
                } else {
                    other.push(c);
                }
            }
        }
        // 条件里有逗号的靠后。
        let plain = |e: &Expr| {
            let mut yes = true;
            e.each(&mut |e| yes &= !matches!(e, Expr::Comma(..)));
            yes
        };
        for list in [&mut good, &mut other] {
            list.sort_by_key(|c| !plain(&c.0));
        }
        good.extend(other);
        good
    }

    /// 编回去是不是正好是 `from..=to`。
    pub(super) fn agrees(&self, cx: &Cx, piece: Piece<'_>, from: usize, to: usize) -> bool {
        let back = matches!(piece, Piece::Back(_));
        let place = Place { frame: self.low(from, to).unwrap_or(cx.base), slots: &self.slots, withs: &cx.withs, tries: cx.tries, base: None };
        let Ok(code) = compile::piece(piece, &place) else { return false };
        let Some(range) = self.ins.get(from..=to) else { return false };
        let n = code.len();
        n == range.len()
            && code.iter().zip(range).enumerate().all(|(k, (a, b))| {
                a.op == b.op
                    && match (target(a), target(b)) {
                        (Some(t), Some(u)) => (k + 1 == n && (back || t == usize::MAX)) || thread(self.ins, a.op, from + t) == u,
                        _ => a.args == b.args,
                    }
            })
    }

    pub(super) fn ternary(&self, cx: &Cx, st: &mut St, k: usize, stop: usize) -> Result<Option<usize>> {
        let key: Attempt = (k, stop, cx.base, st.regs.keys().copied().collect(), cx.withs.clone(), st.begin);
        if self.plain.borrow().contains(&key) {
            return Ok(None);
        }
        let r = self.ternary_inner(cx, st, k, stop);
        if !matches!(r, Ok(Some(_))) {
            self.plain.borrow_mut().insert(key);
        }
        r
    }

    pub(super) fn ternary_inner(&self, cx: &Cx, st: &mut St, k: usize, stop: usize) -> Result<Option<usize>> {
        let (nodes, _) = self.gather(cx, st, k, stop)?;
        for (cond, b, e) in self.conditions(cx, &nodes, None).into_iter().filter(|c| c.2 > c.1 && c.2 <= stop) {
            let Some(x) = self.jump_at(e - 1) else { continue };
            // 汇合处；里层的会接着跳到外层的去。
            let join = if x >= e && x <= stop {
                x
            } else if self.jump_at(stop).is_some() && thread(self.ins, "jmp", stop) == x {
                stop
            } else {
                continue;
            };
            let Some(live) = self.live.get(join) else { continue };
            let fresh: Vec<usize> = live.iter().filter(|r| *r == 0 || (*r as i32 >= cx.base && !st.regs.contains_key(&(*r as i32)))).collect();
            let [r] = fresh.as_slice() else { continue };
            let mut base = st.clone();
            base.flag = None;
            base.float.clear();
            let (mut s1, mut s2) = (base.clone(), base.clone());
            if self.value(cx, &mut s1, b, e - 1).is_err() || self.value(cx, &mut s2, e, join).is_err() {
                continue;
            }
            let pick = |s: &mut St| -> Option<Expr> {
                let v = if *r == 0 { s.flag.take() } else { s.regs.remove(&(*r as i32)) }?;
                Some(self.lead(s, v))
            };
            let (Some(v1), Some(v2)) = (pick(&mut s1), pick(&mut s2)) else { continue };
            let float = std::mem::take(&mut st.float);
            st.flag = None;
            let mut v = Expr::Cond(Box::new(cond), Box::new(v1), Box::new(v2));
            for f in float.into_iter().rev() {
                v = Expr::Comma(Box::new(f), Box::new(v));
            }
            if *r == 0 {
                st.flag = Some(v);
            } else {
                st.regs.insert(*r as i32, v);
            }
            return Ok(Some(join));
        }
        Ok(None)
    }

    /// 从一条语句的开头执行。
    pub(super) fn run(&self, cx: &Cx, st: &mut St, mut i: usize, stop: usize, out: &mut Vec<Expr>) -> Result<End> {
        loop {
            self.burn()?;
            if i == stop {
                ensure!(st.regs.is_empty() && st.flag.is_none(), "{}", tr!("末尾还有没用的值", "unused values at the end"));
                return Ok(End::Stop);
            }
            let x = self.at(i)?;
            match x.op {
                "jf" | "jnf" => match self.branch(cx, st, i, stop)? {
                    Some(n) => {
                        i = n;
                        self.drop_dead(st, i);
                        continue;
                    }
                    None => {
                        ensure!(st.regs.is_empty() && st.float.is_empty(), "{}", tr!("有没用完的值就跳转", "a jump with pending values"));
                        return Ok(End::Cond(i));
                    }
                },
                "srv" | "throw" => {
                    let Some(Operand::Reg(r)) = x.args.first() else { bail!("{}", tr!("操作数不是寄存器", "operand is not a register")) };
                    let v = self.read(cx, st, *r)?;
                    let v = self.lead(st, v);
                    return Ok(if x.op == "srv" { End::Return(v, i + 1) } else { End::Throw(v, i + 1) });
                }
                _ => {}
            }
            if x.op == "global"
                && let Some(n) = self.literal(cx, st, i)?
            {
                i = n;
                // 没人用的数组。
                self.unused(st, i, out);
                if !self.busy(cx, i) {
                    return Ok(End::Done(i));
                }
                continue;
            }
            let e = self.step(cx, st, i)?;
            self.drop_dead(st, i + 1);
            i += 1;
            if let Some(e) = e {
                if st.regs.keys().any(|r| *r >= cx.base) {
                    st.float.push(e);
                } else {
                    out.push(e);
                }
            }
            if !self.busy(cx, i) && st.float.is_empty() {
                return Ok(End::Done(i));
            }
        }
    }

    pub(super) fn unused(&self, st: &mut St, i: usize, out: &mut Vec<Expr>) {
        let Some(l) = self.live.get(i) else { return };
        let dead: Vec<i32> = st.regs.keys().copied().filter(|r| !l.has(*r as usize)).collect();
        for r in dead {
            out.extend(st.regs.remove(&r));
        }
    }
}

/// 后置的式子是不是在改条件里的变量。
pub(super) fn counts(post: &Expr, cond: Option<&Expr>) -> bool {
    match post {
        Expr::Comma(a, b) => counts(a, cond) && counts(b, cond),
        Expr::Assign(_, l, _) | Expr::Unary(Unary::PostInc | Unary::PostDec | Unary::Inc | Unary::Dec, l) => {
            let mut used = false;
            if let Some(c) = cond {
                c.each(&mut |e| used |= e == l.as_ref());
            }
            used
        }
        _ => false,
    }
}

/// `(a = b, b = 原来的 a)` 是 `a <-> b`。
pub(super) fn swap(e: Expr) -> Expr {
    if let Expr::Assign(None, b, v) = &e
        && let Expr::Comma(first, a) = v.as_ref()
        && let Expr::Assign(None, a2, b2) = first.as_ref()
        && a == a2
        && b == b2
    {
        return Expr::Swap(a.clone(), b.clone());
    }
    e
}

pub(super) fn comma(a: &Expr, b: &Expr) -> Expr {
    Expr::Comma(Box::new(a.clone()), Box::new(b.clone()))
}

/// 反过来的写法：现在的在前。
pub(super) fn modes(now: u8) -> [u8; 3] {
    match now {
        0 => [0, 1, 2],
        1 => [1, 0, 2],
        _ => [2, 1, 0],
    }
}

/// 变量的 `++`、`--`。
pub(super) fn steps(e: &Expr) -> bool {
    matches!(e, Expr::Unary(Unary::PostInc | Unary::PostDec, x) if matches!(x.as_ref(), Expr::Symbol(n) if slot_of(n).is_some()))
}

pub(super) fn is_compare(e: &Expr) -> bool {
    matches!(e, Expr::Binary(op, ..) if compile::compare(*op).is_some())
}

/// 最左边的条件是比较（`not`：是 `!`）：反过来写时从它开始反。
pub(super) fn leftmost(e: &Expr, not: bool) -> bool {
    match e {
        Expr::Binary(Binary::And | Binary::Or, a, _) => leftmost(a, not),
        Expr::Unary(Unary::Not, _) => not,
        e => is_compare(e),
    }
}
