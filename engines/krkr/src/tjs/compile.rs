//! 语法树 → TJS2 指令：照引擎的 tjsInterCodeGen.cpp 一句一句来。反编译的结果用它编回去核对。

use anyhow::{Context, Result, bail};

use super::ast::*;

/// 常量。
#[derive(Debug, Clone, PartialEq)]
pub enum Konst {
    Void,
    Null,
    /// 函数、类等对象的编号。
    Object(usize),
    Int(i64),
    /// 浮点数的位。
    Real(u64),
    Str(String),
    Octet(Vec<u8>),
}

/// 实参。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CallArgs {
    Omit,
    /// （0 普通、1 展开、2 展开没有名字的，寄存器）。
    Expand(Vec<(i32, i32)>),
    List(Vec<i32>),
}

#[derive(Debug, Clone, PartialEq)]
pub enum Operand {
    Reg(i32),
    Num(i32),
    Const(Konst),
    /// 第几条指令。
    Target(usize),
    Args(CallArgs),
}

#[derive(Debug, Clone, PartialEq)]
pub struct Ins {
    pub op: &'static str,
    pub args: Vec<Operand>,
}

/// 哪种对象。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Top,
    Function,
    Expr,
    Setter,
    Getter,
    Class,
    Super,
}

/// 一个对象的源码。
#[derive(Debug, Clone)]
pub struct Source<'a> {
    pub kind: Kind,
    pub name: &'a str,
    pub params: &'a [Param],
    pub rest: Option<&'a Collapse>,
    pub body: &'a [Stmt],
    /// 类的父类。
    pub extends: &'a [Expr],
    /// 所在的类的第一个父类（`super`）。
    pub base: Option<&'a Expr>,
}

const NEEDED: u8 = 1;
const CFLAG: u8 = 2;

/// 条件在标志里；`FLAG_I` 是反的。
const FLAG: i32 = i32::MIN;
const FLAG_I: i32 = i32::MIN + 1;

fn is_flag(r: i32) -> bool {
    r == FLAG || r == FLAG_I
}

/// 子操作。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Sub {
    None,
    Equal,
    Op(Binary),
    PreInc,
    PreDec,
    PostInc,
    PostDec,
    Delete,
    Call,
    IgnoreGet,
    IgnoreSet,
    Typeof,
}

#[derive(Debug, Clone, Copy)]
struct Param2 {
    sub: Sub,
    addr: i32,
}

const PLAIN: Param2 = Param2 { sub: Sub::None, addr: 0 };

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum NestKind {
    Block,
    While,
    DoWhile,
    For,
    Switch,
    If,
    Try,
    Catch,
    With,
}

#[derive(Debug, Clone)]
struct Nest {
    kind: NestKind,
    exits: Vec<usize>,
    continues: Vec<usize>,
    start: usize,
    patch1: Option<usize>,
    patch2: Option<usize>,
    first: bool,
    reg: i32,
    created: bool,
}

impl Nest {
    fn new(kind: NestKind) -> Self {
        Self { kind, exits: Vec::new(), continues: Vec::new(), start: 0, patch1: None, patch2: None, first: true, reg: 0, created: false }
    }
}

/// 局部变量的名字空间。
#[derive(Debug, Default)]
struct Names {
    levels: Vec<(usize, Vec<Option<String>>)>,
}

impl Names {
    fn count(&self) -> usize {
        self.levels.iter().map(|l| l.1.len()).sum()
    }

    fn push(&mut self) {
        let n = self.count();
        self.levels.push((n, Vec::new()));
    }

    fn pop(&mut self) {
        self.levels.pop();
    }

    fn find(&self, name: &str) -> Option<usize> {
        self.levels.iter().rev().find_map(|(start, list)| list.iter().position(|x| x.as_deref() == Some(name)).map(|n| start + n))
    }

    fn add(&mut self, name: &str) {
        let Some((_, list)) = self.levels.last_mut() else { return };
        if list.iter().any(|x| x.as_deref() == Some(name)) {
            return;
        }
        match list.iter_mut().find(|x| x.is_none()) {
            Some(x) => *x = Some(name.to_owned()),
            None => list.push(Some(name.to_owned())),
        }
    }

    fn remove(&mut self, name: &str) {
        if let Some((_, list)) = self.levels.last_mut() {
            for x in list.iter_mut().filter(|x| x.as_deref() == Some(name)) {
                *x = None;
            }
        }
    }
}

/// 展开、普通的实参：（类型，寄存器）。
#[derive(Debug, Default)]
struct Calling {
    list: Vec<(i32, i32)>,
    expand: bool,
    omit: bool,
}

struct Gen<'a> {
    kind: Kind,
    ins: Vec<Ins>,
    names: Names,
    nests: Vec<Nest>,
    frame: i32,
    global: bool,
    base: Option<&'a Expr>,
    calls: Vec<Calling>,
    arrays: Vec<(i32, i32)>,
    /// 登记的函数：（对象，名字，换 this）。
    registered: Vec<(usize, String, bool)>,
    /// 登记插在哪。
    point: usize,
}

type Out = Result<i32>;

/// 编一个对象。
pub fn compile(s: &Source<'_>) -> Result<Vec<Ins>> {
    let mut g = Gen {
        kind: s.kind,
        ins: Vec::new(),
        names: Names::default(),
        nests: Vec::new(),
        frame: 1,
        global: false,
        base: s.base,
        calls: Vec::new(),
        arrays: Vec::new(),
        registered: Vec::new(),
        point: 0,
    };
    match s.kind {
        Kind::Top => g.statements(s.body)?,
        Kind::Super => {
            for e in s.extends {
                let mut fr = g.frame;
                let r = g.node(&mut fr, e, NEEDED, PLAIN)?;
                g.put("srv", [Operand::Reg(r)]);
                g.put("ret", []);
                g.put("nop", []);
            }
            return Ok(g.ins);
        }
        Kind::Class => {
            g.put("const", [Operand::Reg(1), Operand::Const(Konst::Str(s.name.to_owned()))]);
            g.put("addci", [Operand::Reg(-1), Operand::Reg(1)]);
            g.put("cl", [Operand::Reg(1)]);
            g.point = g.ins.len();
            for e in s.extends {
                let mut fr = g.frame;
                let r = g.node(&mut fr, e, NEEDED, PLAIN)?;
                g.put("chgthis", [Operand::Reg(r), Operand::Reg(-1)]);
                g.put("call", [Operand::Reg(0), Operand::Reg(r), Operand::Args(CallArgs::List(Vec::new()))]);
                g.point = g.ins.len();
            }
            g.enter_block();
            g.statements(s.body)?;
            g.exit_block();
        }
        Kind::Function | Kind::Expr | Kind::Setter | Kind::Getter => {
            g.enter_block();
            for (n, p) in s.params.iter().enumerate() {
                g.names.add(&p.name);
                if let Some(d) = &p.default {
                    let r = -3 - n as i32;
                    g.put("cdeq", [Operand::Reg(r), Operand::Reg(0)]);
                    let j = g.jump("jnf");
                    let mut fr = g.frame;
                    let v = g.node(&mut fr, d, NEEDED, PLAIN)?;
                    g.put("cp", [Operand::Reg(r), Operand::Reg(v)]);
                    g.patch(j);
                }
            }
            if let Some(Collapse::Named(n)) = s.rest {
                g.names.add(n);
            }
            g.block(s.body)?;
            g.exit_block();
        }
    }
    g.put("srv", [Operand::Reg(0)]);
    g.put("ret", []);
    g.finish()
}

/// 一小段。
#[derive(Debug, Clone, Copy)]
pub enum Piece<'a> {
    /// 条件和后面的跳转。
    Cond(&'a Expr),
    /// do while 的条件。
    Back(&'a Expr),
    Stmt(&'a Stmt),
}

/// 一小段在哪：临时寄存器从几号起、局部变量的名字、`with` 的寄存器、外面有几层 try。
#[derive(Debug)]
pub struct Place<'a> {
    pub frame: i32,
    pub slots: &'a [String],
    pub withs: &'a [i32],
    pub tries: usize,
    pub base: Option<&'a Expr>,
}

/// 编一小段（跳转没有接着跳；最后的跳转没有填）。
pub fn piece(p: Piece<'_>, at: &Place<'_>) -> Result<Vec<Ins>> {
    let names = Names { levels: vec![(0, at.slots.iter().cloned().map(Some).collect())] };
    let mut nests: Vec<Nest> = (0..at.tries).map(|_| Nest::new(NestKind::Try)).collect();
    nests.extend(at.withs.iter().map(|r| Nest { reg: *r, ..Nest::new(NestKind::With) }));
    let mut g = Gen {
        kind: Kind::Function,
        ins: Vec::new(),
        names,
        nests,
        frame: at.frame,
        global: false,
        base: at.base,
        calls: Vec::new(),
        arrays: Vec::new(),
        registered: Vec::new(),
        point: 0,
    };
    match p {
        Piece::Cond(e) => {
            let inv = g.cond(e)?;
            g.jump(if inv { "jf" } else { "jnf" });
        }
        Piece::Back(e) => {
            let inv = g.cond(e)?;
            g.jump(if inv { "jnf" } else { "jf" });
        }
        Piece::Stmt(s) => g.stmt(s)?,
    }
    Ok(g.ins)
}

impl<'a> Gen<'a> {
    fn put<const N: usize>(&mut self, op: &'static str, args: [Operand; N]) -> usize {
        self.ins.push(Ins { op, args: args.into() });
        self.ins.len() - 1
    }

    fn jump(&mut self, op: &'static str) -> usize {
        self.put(op, [Operand::Target(usize::MAX)])
    }

    fn jump_to(&mut self, op: &'static str, at: usize) {
        self.put(op, [Operand::Target(at)]);
    }

    fn patch(&mut self, j: usize) {
        self.patch_to(j, self.ins.len());
    }

    fn patch_to(&mut self, j: usize, at: usize) {
        if let Some(Operand::Target(t)) = self.ins.get_mut(j).and_then(|i| i.args.first_mut()) {
            *t = at;
        }
    }

    /// 登记、跳转接跳转。
    fn finish(mut self) -> Result<Vec<Ins>> {
        let mut extra: Vec<Ins> = Vec::new();
        let at = self.point;
        if !self.registered.is_empty() {
            for (object, name, change) in &self.registered {
                extra.push(Ins { op: "const", args: vec![Operand::Reg(1), Operand::Const(Konst::Object(*object))] });
                if *change {
                    extra.push(Ins { op: "chgthis", args: vec![Operand::Reg(1), Operand::Reg(-1)] });
                }
                extra.push(Ins { op: "spds", args: vec![Operand::Reg(-1), Operand::Const(Konst::Str(name.clone())), Operand::Reg(1)] });
            }
            extra.push(Ins { op: "cl", args: vec![Operand::Reg(1)] });
        }
        if self.kind == Kind::Class {
            extra.push(Ins { op: "regmember", args: Vec::new() });
        }
        let n = extra.len();
        for i in &mut self.ins {
            for a in &mut i.args {
                if let Operand::Target(t) = a
                    && *t >= at
                    && *t != usize::MAX
                {
                    *t += n;
                }
            }
        }
        self.ins.splice(at..at, extra);
        let len = self.ins.len();
        for k in 0..len {
            let Some(Ins { op, args }) = self.ins.get(k) else { continue };
            if let Some(Operand::Target(t)) = args.first() {
                anyhow::ensure!(*t <= len, "{}", tr!("跳转没有填目标", "a jump was not patched"));
                let t = thread(&self.ins, op, *t);
                self.patch_to(k, t);
            }
        }
        Ok(self.ins)
    }

    // ───────────────────────────── 语句 ─────────────────────────────

    fn enter_block(&mut self) {
        self.names.push();
        self.nests.push(Nest::new(NestKind::Block));
    }

    fn exit_block(&mut self) {
        self.nests.pop();
        self.names.pop();
    }

    fn block(&mut self, b: &'a [Stmt]) -> Result<()> {
        self.enter_block();
        self.statements(b)?;
        self.exit_block();
        Ok(())
    }

    fn statements(&mut self, b: &'a [Stmt]) -> Result<()> {
        b.iter().try_for_each(|s| self.stmt(s))
    }

    fn expr(&mut self, e: &'a Expr) -> Result<()> {
        let mut fr = self.frame;
        self.node(&mut fr, e, 0, PLAIN)?;
        Ok(())
    }

    /// 条件：返回是不是反的。
    fn cond(&mut self, e: &'a Expr) -> Result<bool> {
        let mut fr = self.frame;
        let r = self.node(&mut fr, e, NEEDED | CFLAG, PLAIN)?;
        if !is_flag(r) {
            self.put("tt", [Operand::Reg(r)]);
        }
        Ok(r == FLAG_I)
    }

    fn top(&mut self) -> Result<&mut Nest> {
        self.nests.last_mut().context(tr!("没有外层", "no enclosing statement"))
    }

    fn exits(&mut self) -> Result<()> {
        for j in std::mem::take(&mut self.top()?.exits) {
            self.patch(j);
        }
        Ok(())
    }

    fn stmt(&mut self, s: &'a Stmt) -> Result<()> {
        match s {
            Stmt::Empty => {}
            Stmt::Expr(e) => self.expr(e)?,
            Stmt::Var(list) => {
                for (n, e) in list {
                    self.var(n, e.as_ref())?;
                }
            }
            Stmt::Function(f) => self.register(f.object, f.name.as_deref().unwrap_or_default(), true, true)?,
            Stmt::Property(p) => self.register(p.object, &p.name, true, false)?,
            Stmt::Class(c) => self.register(c.object, &c.name, false, false)?,
            Stmt::Block(b) => self.block(b)?,
            Stmt::If(c, a, b) => {
                let inv = self.cond(c)?;
                let j = self.jump(if inv { "jf" } else { "jnf" });
                self.nests.push(Nest::new(NestKind::If));
                self.stmt(a)?;
                self.nests.pop();
                self.patch(j);
                if let Some(b) = b {
                    let k = self.jump("jmp");
                    self.patch(j);
                    self.nests.push(Nest::new(NestKind::If));
                    self.stmt(b)?;
                    self.nests.pop();
                    self.patch(k);
                }
            }
            Stmt::While(c, b) => {
                let mut n = Nest::new(NestKind::While);
                n.start = self.ins.len();
                let start = n.start;
                self.nests.push(n);
                let inv = self.cond(c)?;
                let j = self.jump(if inv { "jf" } else { "jnf" });
                self.top()?.exits.push(j);
                self.stmt(b)?;
                self.jump_to("jmp", start);
                self.exits()?;
                self.nests.pop();
            }
            Stmt::DoWhile(b, c) => {
                let mut n = Nest::new(NestKind::DoWhile);
                n.start = self.ins.len();
                let start = n.start;
                self.nests.push(n);
                self.stmt(b)?;
                for j in std::mem::take(&mut self.top()?.continues) {
                    self.patch(j);
                }
                let inv = self.cond(c)?;
                self.jump_to(if inv { "jnf" } else { "jf" }, start);
                self.exits()?;
                self.nests.pop();
            }
            Stmt::For(a, c, p, b) => {
                self.nests.push(Nest::new(NestKind::For));
                let at = self.nests.len() - 1;
                self.names.push();
                if let Some(a) = a {
                    self.stmt(a)?;
                }
                let start = self.ins.len();
                if let Some(n) = self.nests.get_mut(at) {
                    n.start = start;
                }
                if let Some(c) = c {
                    let inv = self.cond(c)?;
                    let j = self.jump(if inv { "jf" } else { "jnf" });
                    if let Some(n) = self.nests.get_mut(at) {
                        n.exits.push(j);
                    }
                }
                self.stmt(b)?;
                for j in std::mem::take(&mut self.top()?.continues) {
                    self.patch(j);
                }
                if let Some(p) = p {
                    self.expr(p)?;
                }
                self.jump_to("jmp", start);
                self.exits()?;
                self.names.pop();
                self.nests.pop();
            }
            Stmt::Switch(e, b) => self.switch(e, b)?,
            Stmt::Case(_) => bail!("{}", tr!("case 不在 switch 里", "case outside switch")),
            Stmt::With(e, b) => {
                let mut fr = self.frame;
                let r = self.node(&mut fr, e, NEEDED, PLAIN)?;
                if self.frame != r {
                    self.put("cp", [Operand::Reg(self.frame), Operand::Reg(r)]);
                }
                let mut n = Nest::new(NestKind::With);
                n.reg = self.frame;
                self.nests.push(n);
                self.frame += 1;
                self.enter_block();
                self.stmt(b)?;
                self.exit_block();
                self.frame -= 1;
                self.nests.pop();
            }
            Stmt::Try(a, name, b) => {
                let j = self.put("entry", [Operand::Target(usize::MAX), Operand::Reg(self.frame)]);
                self.nests.push(Nest::new(NestKind::Try));
                self.stmt(a)?;
                self.put("extry", []);
                let k = self.jump("jmp");
                self.patch(j);
                self.top()?.kind = NestKind::Catch;
                if let Some(n) = name {
                    self.top()?.created = true;
                    self.enter_block();
                    self.local(n, self.frame);
                }
                self.stmt(b)?;
                if name.is_some() {
                    self.exit_block();
                }
                self.patch(k);
                self.nests.pop();
            }
            Stmt::Throw(e) => {
                let mut fr = self.frame;
                let r = self.node(&mut fr, e, NEEDED, PLAIN)?;
                self.put("throw", [Operand::Reg(r)]);
            }
            Stmt::Return(e) => {
                let mut r = 0;
                if let Some(e) = e {
                    let mut fr = self.frame;
                    r = self.node(&mut fr, e, NEEDED, PLAIN)?;
                }
                self.put("srv", [Operand::Reg(r)]);
                for _ in 0..self.nests.iter().filter(|n| n.kind == NestKind::Try).count() {
                    self.put("extry", []);
                }
                self.put("ret", []);
            }
            Stmt::Break => {
                for k in (0..self.nests.len()).rev() {
                    match self.nests.get(k).map(|n| n.kind) {
                        Some(NestKind::Switch | NestKind::While | NestKind::DoWhile | NestKind::For) => {
                            let j = self.jump("jmp");
                            if let Some(n) = self.nests.get_mut(k) {
                                n.exits.push(j);
                            }
                            return Ok(());
                        }
                        Some(NestKind::Try) => {
                            self.put("extry", []);
                        }
                        _ => {}
                    }
                }
                bail!("{}", tr!("break 不在循环里", "break outside a loop"));
            }
            Stmt::Continue => {
                for k in (0..self.nests.len()).rev() {
                    match self.nests.get(k).map(|n| (n.kind, n.start)) {
                        Some((NestKind::While, start)) => {
                            self.jump_to("jmp", start);
                            return Ok(());
                        }
                        Some((NestKind::DoWhile | NestKind::For, _)) => {
                            let j = self.jump("jmp");
                            if let Some(n) = self.nests.get_mut(k) {
                                n.continues.push(j);
                            }
                            return Ok(());
                        }
                        Some((NestKind::Try, _)) => {
                            self.put("extry", []);
                        }
                        _ => {}
                    }
                }
                bail!("{}", tr!("continue 不在循环里", "continue outside a loop"));
            }
            Stmt::Debugger => {
                self.put("debugger", []);
            }
        }
        Ok(())
    }

    fn switch(&mut self, e: &'a Expr, b: &'a [Stmt]) -> Result<()> {
        let mut fr = self.frame;
        let r = self.node(&mut fr, e, NEEDED, PLAIN)?;
        if self.frame != r {
            self.put("cp", [Operand::Reg(self.frame), Operand::Reg(r)]);
        }
        let mut n = Nest::new(NestKind::Switch);
        n.reg = self.frame;
        let reg = self.frame;
        self.nests.push(n);
        let at = self.nests.len() - 1;
        self.frame += 1;
        // 大括号本身一层，switch 一层。
        self.enter_block();
        self.enter_block();
        for s in b {
            let Stmt::Case(c) = s else {
                self.stmt(s)?;
                continue;
            };
            let first = self.nests.get(at).is_some_and(|n| n.first);
            let skip = if first { None } else { Some(self.jump("jmp")) };
            self.exit_block();
            if let Some(j) = self.nests.get(at).and_then(|n| n.patch1) {
                self.patch(j);
            }
            let j = match c {
                Some(c) => {
                    let mut fr = self.frame;
                    let r = self.node(&mut fr, c, NEEDED, PLAIN)?;
                    self.put("ceq", [Operand::Reg(reg), Operand::Reg(r)]);
                    self.jump("jnf")
                }
                None => {
                    let j = self.jump("jmp");
                    let here = self.ins.len();
                    if let Some(n) = self.nests.get_mut(at) {
                        n.patch2 = Some(here);
                    }
                    j
                }
            };
            if let Some(n) = self.nests.get_mut(at) {
                n.patch1 = Some(j);
                n.first = false;
            }
            if let Some(k) = skip {
                self.patch(k);
            }
            self.enter_block();
        }
        self.exit_block();
        self.exit_block();
        let (first, patch1, patch2) = self.nests.get(at).map_or((true, None, None), |n| (n.first, n.patch1, n.patch2));
        let skip = if first { None } else { Some(self.jump("jmp")) };
        if let Some(j) = patch1 {
            self.patch(j);
        }
        if let Some(p) = patch2 {
            self.jump_to("jmp", p);
        }
        if let Some(k) = skip {
            self.patch(k);
        }
        self.exits()?;
        self.frame -= 1;
        self.nests.pop();
        Ok(())
    }

    /// `local`：在函数里的函数是局部变量。
    fn register(&mut self, object: Option<usize>, name: &str, change: bool, local: bool) -> Result<()> {
        let object = object.context(tr!("没有对象编号", "no object number"))?;
        match self.kind {
            Kind::Top => self.registered.push((object, name.to_owned(), change)),
            Kind::Function if local => {
                let fr = self.frame;
                self.put("const", [Operand::Reg(fr), Operand::Const(Konst::Object(object))]);
                self.local(name, fr);
            }
            _ => {}
        }
        Ok(())
    }

    fn var(&mut self, name: &str, e: Option<&'a Expr>) -> Result<()> {
        let mut r = 0;
        if let Some(e) = e {
            let mut fr = self.frame;
            r = self.node(&mut fr, e, NEEDED, PLAIN)?;
        }
        self.local(name, r);
        Ok(())
    }

    fn local(&mut self, name: &str, init: i32) {
        let base = if self.kind == Kind::Class { 2 } else { 1 };
        if self.names.levels.len() < base {
            self.put("spds", [Operand::Reg(-1), Operand::Const(Konst::Str(name.to_owned())), Operand::Reg(init)]);
            return;
        }
        self.names.add(name);
        let n = self.names.find(name).map_or(0, |n| -(n as i32) - 3);
        if init != 0 {
            self.put("cp", [Operand::Reg(n), Operand::Reg(init)]);
        } else {
            self.put("cl", [Operand::Reg(n)]);
        }
    }

    // ───────────────────────────── 式子 ─────────────────────────────

    /// 放进临时寄存器。
    fn in_frame(&mut self, frame: &mut i32, r: i32) -> i32 {
        if r > 0 {
            return r;
        }
        self.put("cp", [Operand::Reg(*frame), Operand::Reg(r)]);
        *frame += 1;
        *frame - 1
    }

    fn node(&mut self, frame: &mut i32, e: &'a Expr, rt: u8, p: Param2) -> Out {
        let needed = rt & NEEDED != 0;
        let modify = p.sub != Sub::None;
        let refuse = || -> Result<()> { bail!("{}", tr!("这里不能赋值", "cannot assign here")) };
        match e {
            Expr::Const(v) => {
                if modify {
                    refuse()?;
                }
                if !needed {
                    return Ok(0);
                }
                self.constant(*frame, konst(v));
                *frame += 1;
                Ok(*frame - 1)
            }
            Expr::ConstArray(_) | Expr::ConstDict(_) => bail!("{}", tr!("(const) 的数组编不成字节码", "(const) arrays cannot be compiled to bytecode")),
            Expr::Func(f) => {
                if !needed {
                    return Ok(0);
                }
                let object = f.object.context(tr!("没有对象编号", "no object number"))?;
                self.constant(*frame, Konst::Object(object));
                *frame += 1;
                Ok(*frame - 1)
            }
            Expr::Void => Ok(0),
            Expr::This => {
                if modify {
                    refuse()?;
                }
                Ok(-1)
            }
            Expr::Global => {
                if modify {
                    refuse()?;
                }
                if !needed {
                    return Ok(0);
                }
                self.put("global", [Operand::Reg(*frame)]);
                *frame += 1;
                Ok(*frame - 1)
            }
            Expr::Super => {
                let base = self.base.context(tr!("没有父类", "no super class"))?;
                let old = std::mem::replace(&mut self.global, true);
                let r = self.node(frame, base, rt, p);
                self.global = old;
                r
            }
            Expr::If(a, c) => {
                let r = self.node(frame, c, NEEDED | CFLAG, PLAIN)?;
                if !is_flag(r) {
                    self.put("tt", [Operand::Reg(r)]);
                }
                let j = self.jump(if r == FLAG_I { "jf" } else { "jnf" });
                self.node(frame, a, 0, p)?;
                self.patch(j);
                Ok(0)
            }
            Expr::Binary(Binary::Incontextof, a, b) => {
                if !needed {
                    return Ok(0);
                }
                let r1 = self.node(frame, a, NEEDED, p)?;
                let r2 = self.node(frame, b, NEEDED, PLAIN)?;
                let r1 = self.in_frame(frame, r1);
                self.put("chgthis", [Operand::Reg(r1), Operand::Reg(r2)]);
                Ok(r1)
            }
            Expr::Comma(a, b) => {
                self.node(frame, a, 0, PLAIN)?;
                self.node(frame, b, rt, p)
            }
            Expr::Swap(a, b) => {
                let r1 = self.node(frame, a, NEEDED, PLAIN)?;
                let r1 = self.in_frame(frame, r1);
                let r2 = self.node(frame, b, NEEDED, PLAIN)?;
                self.node(frame, a, 0, Param2 { sub: Sub::Equal, addr: r2 })?;
                self.node(frame, b, 0, Param2 { sub: Sub::Equal, addr: r1 })?;
                Ok(0)
            }
            Expr::Assign(None, l, r) => {
                if modify {
                    refuse()?;
                }
                let v = self.node(frame, r, NEEDED, p)?;
                self.node(frame, l, 0, Param2 { sub: Sub::Equal, addr: v })?;
                Ok(v)
            }
            Expr::Assign(Some(op), l, r) => {
                if modify {
                    refuse()?;
                }
                let v = self.node(frame, r, NEEDED, PLAIN)?;
                self.node(frame, l, rt, Param2 { sub: Sub::Op(*op), addr: v })
            }
            Expr::Cond(c, a, b) => self.ternary(frame, c, a, b, rt, p),
            Expr::Binary(op @ (Binary::Or | Binary::And), a, b) => self.logical(frame, *op == Binary::Or, a, b, rt),
            Expr::Binary(Binary::Instanceof, a, b) => {
                let r1 = self.node(frame, a, NEEDED, PLAIN)?;
                let r1 = self.in_frame(frame, r1);
                let r2 = self.node(frame, b, NEEDED, PLAIN)?;
                self.put("chkins", [Operand::Reg(r1), Operand::Reg(r2)]);
                Ok(r1)
            }
            Expr::Binary(op, a, b) => {
                if modify {
                    refuse()?;
                }
                let r1 = self.node(frame, a, NEEDED, PLAIN)?;
                if let Some((code, set, inv)) = compare(*op) {
                    let r1 = if rt & CFLAG == 0 { self.in_frame(frame, r1) } else { r1 };
                    let r2 = self.node(frame, b, NEEDED, PLAIN)?;
                    self.put(code, [Operand::Reg(r1), Operand::Reg(r2)]);
                    if rt & CFLAG == 0 {
                        self.put(set, [Operand::Reg(r1)]);
                        return Ok(r1);
                    }
                    return Ok(if inv { FLAG_I } else { FLAG });
                }
                let r1 = self.in_frame(frame, r1);
                let r2 = self.node(frame, b, NEEDED, PLAIN)?;
                self.put(arith(*op)?.0, [Operand::Reg(r1), Operand::Reg(r2)]);
                Ok(r1)
            }
            Expr::Unary(op, a) => self.unary(frame, *op, a, rt, p),
            Expr::Call(c, args) => self.call(frame, false, c, args, rt),
            Expr::New(c, args) => self.call(frame, true, c, args, rt),
            Expr::Member(o, n) => {
                let r = self.node(frame, o, NEEDED, PLAIN)?;
                self.access(frame, r, Key::Name(n), rt, p, false)
            }
            Expr::Index(o, k) => {
                let r = self.node(frame, o, NEEDED, PLAIN)?;
                let k = self.node(frame, k, NEEDED, PLAIN)?;
                self.access(frame, r, Key::Reg(k), rt, p, false)
            }
            Expr::WithMember(n) => {
                let r = match self.nests.iter().rev().find(|x| x.kind == NestKind::With) {
                    Some(x) => x.reg,
                    None => {
                        self.put("global", [Operand::Reg(*frame)]);
                        *frame += 1;
                        *frame - 1
                    }
                };
                self.access(frame, r, Key::Name(n), rt, p, false)
            }
            Expr::Symbol(n) => self.symbol(frame, n, rt, p),
            Expr::Array(list) => {
                let f0 = self.object(frame, "Array");
                self.constant(f0 + 1, Konst::Int(0));
                *frame += 2;
                self.arrays.push((f0, f0 + 1));
                for e in list {
                    let start = *frame;
                    let r = match e {
                        Some(e) => self.node(frame, e, NEEDED, PLAIN)?,
                        None => 0,
                    };
                    self.put("spis", [Operand::Reg(f0), Operand::Reg(f0 + 1), Operand::Reg(r)]);
                    self.put("inc", [Operand::Reg(f0 + 1)]);
                    *frame = start;
                }
                self.arrays.pop();
                Ok(if needed { f0 } else { 0 })
            }
            Expr::Dict(list) => {
                let f0 = self.object(frame, "Dictionary");
                *frame += 1;
                for (k, v) in list {
                    let start = *frame;
                    let k = self.node(frame, k, NEEDED, PLAIN)?;
                    let v = self.node(frame, v, NEEDED, PLAIN)?;
                    self.put("spis", [Operand::Reg(f0), Operand::Reg(k), Operand::Reg(v)]);
                    *frame = start;
                }
                Ok(if needed { f0 } else { 0 })
            }
            Expr::RegExp { pattern, flags } => {
                if !needed {
                    return Ok(0);
                }
                let f0 = *frame;
                self.put("global", [Operand::Reg(f0)]);
                self.put("gpd", [Operand::Reg(f0 + 1), Operand::Reg(f0), Operand::Const(Konst::Str("RegExp".into()))]);
                self.constant(f0 + 2, Konst::Str(format!("//{flags}/{pattern}")));
                self.put("new", [Operand::Reg(f0), Operand::Reg(f0 + 1), Operand::Args(CallArgs::List(Vec::new()))]);
                let args = CallArgs::List(vec![f0 + 2]);
                self.put("calld", [Operand::Reg(0), Operand::Reg(f0), Operand::Const(Konst::Str("_compile".into())), Operand::Args(args)]);
                *frame = f0 + 1;
                Ok(f0)
            }
        }
    }

    fn constant(&mut self, r: i32, k: Konst) {
        self.put("const", [Operand::Reg(r), Operand::Const(k)]);
    }

    /// `new global.名字()`，放在 `frame`。
    fn object(&mut self, frame: &mut i32, name: &str) -> i32 {
        let f0 = *frame;
        self.put("global", [Operand::Reg(f0)]);
        self.put("gpd", [Operand::Reg(f0 + 1), Operand::Reg(f0), Operand::Const(Konst::Str(name.to_owned()))]);
        self.put("new", [Operand::Reg(f0), Operand::Reg(f0 + 1), Operand::Args(CallArgs::List(Vec::new()))]);
        f0
    }

    fn ternary(&mut self, frame: &mut i32, c: &'a Expr, a: &'a Expr, b: &'a Expr, rt: u8, p: Param2) -> Out {
        let needed = rt & NEEDED != 0;
        let r = self.node(frame, c, NEEDED | CFLAG, PLAIN)?;
        if !is_flag(r) {
            self.put("tt", [Operand::Reg(r)]);
        }
        let start = *frame;
        let j = self.jump(if r == FLAG_I { "jf" } else { "jnf" });
        let mut r1 = self.node(frame, a, rt, p)?;
        if rt & CFLAG != 0 {
            self.flag(r1, "tt");
        } else if needed && !is_flag(r1) && r1 <= 0 {
            r1 = self.in_frame(frame, r1);
        }
        let end1 = *frame;
        let k = self.jump("jmp");
        self.patch(j);
        *frame = start;
        let r2 = self.node(frame, b, rt, p)?;
        if rt & CFLAG != 0 {
            self.flag(r2, "tt");
        } else if needed && !is_flag(r1) && r1 != r2 {
            self.put("cp", [Operand::Reg(r1), Operand::Reg(r2)]);
            *frame += 1;
        }
        self.patch(k);
        *frame = (*frame).max(end1);
        Ok(if rt & CFLAG != 0 { FLAG } else { r1 })
    }

    fn flag(&mut self, r: i32, test: &'static str) {
        if !is_flag(r) {
            self.put(test, [Operand::Reg(r)]);
        } else if r == FLAG_I {
            self.put("nf", []);
        }
    }

    fn logical(&mut self, frame: &mut i32, or: bool, a: &'a Expr, b: &'a Expr, rt: u8) -> Out {
        let mut r1 = self.node(frame, a, NEEDED | CFLAG, PLAIN)?;
        if !is_flag(r1) {
            self.put("tt", [Operand::Reg(r1)]);
        }
        let inv = r1 == FLAG_I;
        let j = self.jump(if or != inv { "jf" } else { "jnf" });
        let r2 = self.node(frame, b, NEEDED | CFLAG, PLAIN)?;
        if !is_flag(r2) {
            self.put(if inv { "tf" } else { "tt" }, [Operand::Reg(r2)]);
        } else if inv != (r2 == FLAG_I) {
            self.put("nf", []);
        }
        self.patch(j);
        if rt & CFLAG != 0 {
            return Ok(if inv { FLAG_I } else { FLAG });
        }
        if is_flag(r1) || r1 <= 0 {
            r1 = *frame;
            *frame += 1;
        }
        self.put(if inv { "setnf" } else { "setf" }, [Operand::Reg(r1)]);
        Ok(r1)
    }

    fn unary(&mut self, frame: &mut i32, op: Unary, a: &'a Expr, rt: u8, p: Param2) -> Out {
        let needed = rt & NEEDED != 0;
        let code = match op {
            Unary::Not => {
                let r = self.node(frame, a, rt, PLAIN)?;
                if rt & CFLAG == 0 {
                    let r = self.in_frame(frame, r);
                    self.put("lnot", [Operand::Reg(r)]);
                    return Ok(r);
                }
                if !is_flag(r) {
                    self.put("tf", [Operand::Reg(r)]);
                    return Ok(FLAG);
                }
                return Ok(if r == FLAG_I { FLAG } else { FLAG_I });
            }
            Unary::Typeof => {
                if matches!(a, Expr::Member(..) | Expr::Index(..) | Expr::WithMember(_)) {
                    return self.node(frame, a, NEEDED, Param2 { sub: Sub::Typeof, addr: 0 });
                }
                "typeof"
            }
            Unary::Delete | Unary::Inc | Unary::Dec | Unary::PostInc | Unary::PostDec => {
                let sub = match op {
                    Unary::Delete => Sub::Delete,
                    Unary::Inc => Sub::PreInc,
                    Unary::Dec => Sub::PreDec,
                    Unary::PostInc => Sub::PostInc,
                    _ => Sub::PostDec,
                };
                return self.node(frame, a, rt, Param2 { sub, addr: 0 });
            }
            Unary::IgnoreProp => {
                let sub = match p.sub {
                    Sub::None => Sub::IgnoreGet,
                    Sub::Equal => Sub::IgnoreSet,
                    _ => bail!("{}", tr!("这里不能赋值", "cannot assign here")),
                };
                return self.node(frame, a, rt, Param2 { sub, addr: p.addr });
            }
            Unary::PropAccess => {
                let r = self.node(frame, a, NEEDED, PLAIN)?;
                return self.access(frame, r, Key::Prop, rt, p, false);
            }
            Unary::BitNot => "bnot",
            Unary::Asc => "asc",
            Unary::Chr => "chr",
            Unary::Plus => "num",
            Unary::Minus => "chs",
            Unary::Invalidate => "inv",
            Unary::Isvalid => "chkinv",
            Unary::Eval => {
                if needed {
                    "eval"
                } else {
                    "eexp"
                }
            }
            Unary::Int => "int",
            Unary::Real => "real",
            Unary::Str => "str",
        };
        let r = self.node(frame, a, NEEDED, PLAIN)?;
        let r = self.in_frame(frame, r);
        self.put(code, [Operand::Reg(r)]);
        Ok(r)
    }

    fn call(&mut self, frame: &mut i32, new: bool, c: &'a Expr, args: &'a Args, rt: u8) -> Out {
        let needed = rt & NEEDED != 0;
        let member = matches!(c, Expr::Member(..) | Expr::Index(..));
        let outside = matches!(c, Expr::Symbol(n) if self.global || self.names.find(n).is_none());
        let direct = !new && (member || outside);
        if !direct && needed {
            *frame += 1;
        }
        self.calls.push(Calling::default());
        let start = *frame;
        if let Args::List(list) = args {
            for a in list {
                let (kind, e) = match a {
                    Arg::Plain(e) => (0, e.as_ref()),
                    Arg::Expand(Some(e)) => (1, Some(e)),
                    Arg::Expand(None) => (2, None),
                };
                let r = match e {
                    Some(e) => self.node(frame, e, NEEDED, PLAIN)?,
                    None => 0,
                };
                if let Some(c) = self.calls.last_mut() {
                    c.list.push((kind, r));
                    c.expand |= kind != 0;
                }
            }
        } else if let Some(c) = self.calls.last_mut() {
            c.omit = true;
        }
        let r = if direct {
            self.node(frame, c, rt, Param2 { sub: Sub::Call, addr: 0 })?
        } else {
            let o = self.node(frame, c, NEEDED, PLAIN)?;
            let r = if needed { start - 1 } else { 0 };
            let args = self.given();
            self.put(if new { "new" } else { "call" }, [Operand::Reg(r), Operand::Reg(o), Operand::Args(args)]);
            *frame = start;
            r
        };
        self.calls.pop();
        Ok(r)
    }

    fn given(&self) -> CallArgs {
        match self.calls.last() {
            Some(c) if c.omit => CallArgs::Omit,
            Some(c) if c.expand => CallArgs::Expand(c.list.clone()),
            Some(c) => CallArgs::List(c.list.iter().map(|x| x.1).collect()),
            None => CallArgs::List(Vec::new()),
        }
    }

    fn symbol(&mut self, frame: &mut i32, n: &'a str, rt: u8, p: Param2) -> Out {
        let needed = rt & NEEDED != 0;
        let Some(k) = (if self.global { None } else { self.names.find(n) }) else {
            if self.global {
                self.put("global", [Operand::Reg(*frame)]);
                *frame += 1;
                return self.access(frame, *frame - 1, Key::Name(n), rt, p, false);
            }
            return self.access(frame, -2, Key::Name(n), rt, p, true);
        };
        let r = -(k as i32) - 3;
        let own = if needed { r } else { 0 };
        let mut keep = |g: &mut Self| {
            if needed {
                g.put("cp", [Operand::Reg(*frame), Operand::Reg(r)]);
                *frame += 1;
                *frame - 1
            } else {
                0
            }
        };
        match p.sub {
            Sub::None => Ok(r),
            Sub::Equal => {
                self.put("cp", [Operand::Reg(r), Operand::Reg(p.addr)]);
                Ok(0)
            }
            Sub::Op(op) => {
                self.put(arith(op)?.0, [Operand::Reg(r), Operand::Reg(p.addr)]);
                Ok(own)
            }
            Sub::PreInc | Sub::PreDec => {
                self.put(if p.sub == Sub::PreInc { "inc" } else { "dec" }, [Operand::Reg(r)]);
                Ok(own)
            }
            Sub::PostInc | Sub::PostDec => {
                let v = keep(self);
                self.put(if p.sub == Sub::PostInc { "inc" } else { "dec" }, [Operand::Reg(r)]);
                Ok(v)
            }
            Sub::Delete => {
                self.names.remove(n);
                if needed {
                    self.constant(*frame, Konst::Int(1));
                    return Ok(*frame - 1);
                }
                Ok(0)
            }
            _ => bail!("{}", tr!("这里不能赋值", "cannot assign here")),
        }
    }

    /// 成员、下标、属性对象。`proxy`：从 this 代理找的名字。
    fn access(&mut self, frame: &mut i32, o: i32, key: Key<'_>, rt: u8, p: Param2, proxy: bool) -> Out {
        let needed = rt & NEEDED != 0;
        let at = match key {
            Key::Name(n) => vec![Operand::Reg(o), Operand::Const(Konst::Str(n.to_owned()))],
            Key::Reg(k) => vec![Operand::Reg(o), Operand::Reg(k)],
            Key::Prop => vec![Operand::Reg(o)],
        };
        let pick = |d: &'static str, i: &'static str, v: &'static str| match key {
            Key::Name(_) => d,
            Key::Reg(_) => i,
            Key::Prop => v,
        };
        let prop = matches!(key, Key::Prop);
        let target = if needed { *frame } else { 0 };
        let emit = |g: &mut Self, op: &'static str, before: Option<i32>, after: Option<Operand>| {
            let mut args: Vec<Operand> = before.map(Operand::Reg).into_iter().collect();
            args.extend(at.iter().cloned());
            args.extend(after);
            g.ins.push(Ins { op, args });
        };
        let result = |frame: &mut i32| {
            if needed {
                *frame += 1;
                *frame - 1
            } else {
                0
            }
        };
        match p.sub {
            Sub::None => {
                emit(self, pick("gpd", "gpi", "getp"), Some(*frame), None);
                *frame += 1;
                Ok(*frame - 1)
            }
            Sub::IgnoreGet if !prop => {
                emit(self, pick("gpds", "gpis", ""), Some(*frame), None);
                *frame += 1;
                Ok(*frame - 1)
            }
            Sub::Equal => {
                let op = if proxy { pick("spd", "spi", "setp") } else { pick("spde", "spie", "setp") };
                emit(self, op, None, Some(Operand::Reg(p.addr)));
                Ok(p.addr)
            }
            Sub::IgnoreSet if !prop => {
                emit(self, pick("spds", "spis", ""), None, Some(Operand::Reg(p.addr)));
                Ok(p.addr)
            }
            Sub::Op(op) => {
                let a = arith(op)?;
                emit(self, pick(a.1, a.2, a.3), Some(target), Some(Operand::Reg(p.addr)));
                Ok(result(frame))
            }
            Sub::PreInc | Sub::PreDec => {
                let op = if p.sub == Sub::PreInc { pick("incpd", "incpi", "incp") } else { pick("decpd", "decpi", "decp") };
                emit(self, op, Some(target), None);
                Ok(result(frame))
            }
            Sub::PostInc | Sub::PostDec => {
                let mut r = 0;
                if needed {
                    emit(self, pick("gpd", "gpi", "getp"), Some(*frame), None);
                    r = result(frame);
                }
                let op = if p.sub == Sub::PostInc { pick("incpd", "incpi", "incp") } else { pick("decpd", "decpi", "decp") };
                emit(self, op, Some(0), None);
                Ok(r)
            }
            Sub::Typeof if !prop => {
                emit(self, pick("typeofd", "typeofi", ""), Some(target), None);
                Ok(result(frame))
            }
            Sub::Delete if !prop => {
                emit(self, pick("deld", "deli", ""), Some(target), None);
                Ok(result(frame))
            }
            Sub::Call if !prop => {
                let args = self.given();
                emit(self, pick("calld", "calli", ""), Some(target), Some(Operand::Args(args)));
                Ok(result(frame))
            }
            _ => bail!("{}", tr!("这里不能赋值", "cannot assign here")),
        }
    }
}

#[derive(Clone, Copy)]
enum Key<'a> {
    Name(&'a str),
    Reg(i32),
    Prop,
}

/// 跳转最后跳到哪：跳到跳转上的接着跳。
pub fn thread(ins: &[Ins], op: &str, mut at: usize) -> usize {
    // 编译器遇到自己跳自己就停；这里按步数停。
    for _ in 0..ins.len() + 1 {
        let Some(i) = ins.get(at) else { break };
        let Some(Operand::Target(t)) = i.args.first() else { break };
        match i.op {
            "jmp" => {
                if *t == at {
                    break;
                }
                at = *t;
            }
            x if x == op && matches!(op, "jf" | "jnf") => {
                if *t == at {
                    break;
                }
                at = *t;
            }
            "jf" if op == "jnf" => at += 1,
            "jnf" if op == "jf" => at += 1,
            _ => break,
        }
    }
    at
}

fn konst(v: &Value) -> Konst {
    match v {
        Value::Null => Konst::Null,
        Value::Int(n) => Konst::Int(*n),
        Value::Real(f) => Konst::Real(f.to_bits()),
        Value::Str(s) => Konst::Str(s.clone()),
        Value::Octet(b) => Konst::Octet(b.clone()),
    }
}

/// 比较：指令、取值的指令、是不是反的。
pub fn compare(op: Binary) -> Option<(&'static str, &'static str, bool)> {
    Some(match op {
        Binary::Ne => ("ceq", "setnf", true),
        Binary::Eq => ("ceq", "setf", false),
        Binary::DiscNe => ("cdeq", "setnf", true),
        Binary::DiscEq => ("cdeq", "setf", false),
        Binary::Lt => ("clt", "setf", false),
        Binary::Gt => ("cgt", "setf", false),
        Binary::Le => ("cgt", "setnf", true),
        Binary::Ge => ("clt", "setnf", true),
        _ => return None,
    })
}

/// 运算：寄存器、成员、下标、属性对象的指令。
pub const ARITH: [(Binary, &str, &str, &str, &str); 14] = [
    (Binary::Or, "lor", "lorpd", "lorpi", "lorp"),
    (Binary::And, "land", "landpd", "landpi", "landp"),
    (Binary::BitOr, "bor", "borpd", "borpi", "borp"),
    (Binary::BitXor, "bxor", "bxorpd", "bxorpi", "bxorp"),
    (Binary::BitAnd, "band", "bandpd", "bandpi", "bandp"),
    (Binary::Sar, "sar", "sarpd", "sarpi", "sarp"),
    (Binary::Sal, "sal", "salpd", "salpi", "salp"),
    (Binary::Sr, "sr", "srpd", "srpi", "srp"),
    (Binary::Add, "add", "addpd", "addpi", "addp"),
    (Binary::Sub, "sub", "subpd", "subpi", "subp"),
    (Binary::Mod, "mod", "modpd", "modpi", "modp"),
    (Binary::Div, "div", "divpd", "divpi", "divp"),
    (Binary::Idiv, "idiv", "idivpd", "idivpi", "idivp"),
    (Binary::Mul, "mul", "mulpd", "mulpi", "mulp"),
];

fn arith(op: Binary) -> Result<(&'static str, &'static str, &'static str, &'static str)> {
    let a = ARITH.iter().find(|a| a.0 == op).context(tr!("不是运算", "not an operator"))?;
    Ok((a.1, a.2, a.3, a.4))
}

struct ScriptBuilder {
    bodies: Vec<crate::tjs2::Body>,
}

impl ScriptBuilder {
    fn body(&mut self, name: &str, kind: i32, parent: i32) -> usize {
        self.bodies.push(crate::tjs2::Body {
            name: name.to_owned(),
            kind,
            parent,
            args: 0,
            unnamed: 0,
            collapse: -1,
            setter: -1,
            getter: -1,
            ins: Vec::new(),
            properties: Vec::new(),
            defines: None,
        });
        self.bodies.len() - 1
    }

    fn own(&mut self, k: usize, parent: usize) {
        if self.bodies.get(parent).is_some_and(|p| matches!(p.kind, 1 | 6))
            && let Some(cur) = self.bodies.get_mut(k)
            && matches!(cur.kind, 1 | 3 | 6)
        {
            let name = cur.name.clone();
            cur.properties = vec![(name, k)];
        }
    }

    fn function(&mut self, f: &mut Function, parent: usize, base: Option<&Expr>) -> Result<()> {
        let k = self.body(f.name.as_deref().unwrap_or("(anonymous)"), if f.name.is_some() { 1 } else { 2 }, i32::try_from(parent)?);
        f.object = Some(k);
        for d in f.params.iter_mut().filter_map(|p| p.default.as_mut()) {
            self.expr(d, k)?;
        }
        self.list(&mut f.body, k)?;
        let kind = if f.name.is_some() { Kind::Function } else { Kind::Expr };
        let name = f.name.clone().unwrap_or_default();
        let s = Source { kind, name: &name, params: &f.params, rest: f.rest.as_ref(), body: &f.body, extends: &[], base };
        let ins = compile(&s).with_context(|| trf!("无法编译函数 {}", "cannot compile function {}", if name.is_empty() { "<anonymous>" } else { &name }))?;
        if let Some(b) = self.bodies.get_mut(k) {
            b.ins = ins;
            b.args = f.params.len();
            match f.rest {
                Some(Collapse::Named(_)) => b.collapse = i32::try_from(f.params.len())?,
                Some(Collapse::Unnamed) => b.unnamed = 1,
                None => {}
            }
        }
        self.own(k, parent);
        Ok(())
    }

    fn property(&mut self, p: &mut Property, parent: usize, base: Option<&Expr>) -> Result<()> {
        let k = self.body(&p.name, 3, i32::try_from(parent)?);
        p.object = Some(k);
        if let Some((n, body)) = &mut p.setter {
            let g = self.body("", 4, i32::try_from(k)?);
            self.list(body, g)?;
            let params = [Param { name: n.clone(), default: None }];
            let ins = compile(&Source { kind: Kind::Setter, name: "", params: &params, rest: None, body, extends: &[], base })
                .with_context(|| trf!("无法编译属性 {} 的 setter", "cannot compile setter of property {}", p.name))?;
            if let Some(b) = self.bodies.get_mut(g) {
                b.ins = ins;
                b.args = 1;
            }
            if let Some(prop) = self.bodies.get_mut(k) {
                prop.setter = i32::try_from(g)?;
            }
        }
        if let Some(body) = &mut p.getter {
            let g = self.body("", 5, i32::try_from(k)?);
            self.list(body, g)?;
            let ins = compile(&Source { kind: Kind::Getter, name: "", params: &[], rest: None, body, extends: &[], base })
                .with_context(|| trf!("无法编译属性 {} 的 getter", "cannot compile getter of property {}", p.name))?;
            if let Some(b) = self.bodies.get_mut(g) {
                b.ins = ins;
                b.args = 0;
            }
            if let Some(prop) = self.bodies.get_mut(k) {
                prop.getter = i32::try_from(g)?;
            }
        }
        self.own(k, parent);
        Ok(())
    }

    fn class(&mut self, c: &mut Class, parent: usize) -> Result<()> {
        let k = self.body(&c.name, 6, i32::try_from(parent)?);
        c.object = Some(k);
        if !c.extends.is_empty() {
            let g = self.body("", 7, i32::try_from(k)?);
            let s = Source { kind: Kind::Super, name: "", params: &[], rest: None, body: &[], extends: &c.extends, base: None };
            let ins = compile(&s).with_context(|| trf!("无法编译类 {} 的父类表达式", "cannot compile base expressions of class {}", c.name))?;
            if let Some(b) = self.bodies.get_mut(g) {
                b.ins = ins;
            }
        }
        let base = c.extends.first().filter(|_| c.extends.len() == 1).cloned();
        for s in &mut c.body {
            match s {
                Stmt::Function(f) => self.function(f, k, base.as_ref())?,
                Stmt::Property(p) => self.property(p, k, base.as_ref())?,
                Stmt::Class(sub) => self.class(sub, k)?,
                other => self.stmt(other, k)?,
            }
        }
        let s = Source { kind: Kind::Class, name: &c.name, params: &[], rest: None, body: &c.body, extends: &c.extends, base: None };
        let ins = compile(&s).with_context(|| trf!("无法编译类 {}", "cannot compile class {}", c.name))?;
        if let Some(b) = self.bodies.get_mut(k) {
            b.ins = ins;
        }
        self.own(k, parent);
        Ok(())
    }

    fn expr(&mut self, e: &mut Expr, k: usize) -> Result<()> {
        let mut err: Option<anyhow::Error> = None;
        super::decompile::each_mut(e, &mut |node| {
            if err.is_none()
                && let Expr::Func(f) = node
                && let Err(e) = self.function(f, k, None)
            {
                err = Some(e);
            }
        });
        match err {
            Some(e) => Err(e),
            None => Ok(()),
        }
    }

    fn stmt(&mut self, s: &mut Stmt, k: usize) -> Result<()> {
        let mut err: Option<anyhow::Error> = None;
        super::decompile::walk(s, &mut |node| {
            if err.is_some() {
                return;
            }
            let res = match node {
                super::decompile::Walk::Expr(Expr::Func(f)) => self.function(f, k, None),
                super::decompile::Walk::Stmt(Stmt::Function(f)) => self.function(f, k, None),
                super::decompile::Walk::Stmt(Stmt::Property(p)) => self.property(p, k, None),
                super::decompile::Walk::Stmt(Stmt::Class(c)) => self.class(c, k),
                _ => Ok(()),
            };
            if let Err(e) = res {
                err = Some(e);
            }
        });
        match err {
            Some(e) => Err(e),
            None => Ok(()),
        }
    }

    fn list(&mut self, list: &mut [Stmt], k: usize) -> Result<()> {
        for s in list {
            self.stmt(s, k)?;
        }
        Ok(())
    }
}

/// 将完整 TJS 源码编译为 `TJS2100\0` 字节码（经语法解析 → 指令生成 → TJS2 字节码序列化）。
pub fn compile_source(src: &str, name: &str) -> Result<Vec<u8>> {
    let clean = src.strip_prefix('\u{FEFF}').unwrap_or(src);
    let mut stmts = super::parser::script(clean).with_context(|| trf!("无法解析 TJS 源码 {name}", "cannot parse TJS source {name}"))?;
    let mut builder = ScriptBuilder { bodies: Vec::new() };
    let top_name = if name.is_empty() { "global" } else { name };
    let top = builder.body(top_name, 0, -1);
    builder.list(&mut stmts, top)?;
    let s = Source { kind: Kind::Top, name: top_name, params: &[], rest: None, body: &stmts, extends: &[], base: None };
    let ins = compile(&s).with_context(|| trf!("无法编译顶层脚本 {name}", "cannot compile top-level script {name}"))?;
    if let Some(b) = builder.bodies.get_mut(top) {
        b.ins = ins;
    }
    crate::tjs2::build_bodies(top, &builder.bodies).with_context(|| trf!("无法生成 TJS2 字节码 {name}", "cannot build TJS2 bytecode for {name}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compile_source_to_tjs2_bytecode_round_trips() {
        let src = r#"
class Foo extends Base {
    function Foo(x = 1) {
        super.Foo(x);
        this.val = x + 2;
    }
    property v {
        getter { return this.val; }
        setter(n) { this.val = n; }
    }
}
function add(a, b) {
    if (a > 0) {
        return a + b;
    }
    return b;
}
var msg = "hello";
add(1, 2);
"#;
        let bytecode = compile_source(src, "test.tjs").unwrap();
        assert!(crate::tjs2::is_tjs2(&bytecode));
        // 生成的字节码必须能完整反汇编且能再反编译回合法源码。
        let disasm = crate::tjs2::disassemble(&bytecode).unwrap();
        assert!(disasm.contains(".tjs2 100") && disasm.contains("\"hello\""));
        let decompiled = super::super::decompile::source(&bytecode).unwrap();
        assert!(decompiled.contains("class Foo extends Base"));
        assert!(decompiled.contains("function add("));
        assert!(decompiled.contains("\"hello\""));
        // 非法源码返回明确错误。
        assert!(compile_source("function ( { broken", "bad.tjs").is_err());
    }

    #[test]
    fn zero_var_functions_and_toplevel_always_reserve_two_slots_and_validate() {
        // 复现 Hxv4 startup.tjs 场景：顶层无局部变量、嵌套空函数 linkfail/_、匿名函数表达式。
        let src = r#"
function _bootStrap(arg0, arg1) {
    function linkfail(arg0) {
    }
    function _() {
    }
    var cb = function(x) { return x; };
    return cb(arg0);
}
_bootStrap("a", "b");
"#;
        let bc = compile_source(src, "startup.tjs").unwrap();
        let audit = crate::tjs2::validate_bytecode(&bc).expect("compiled bytecode must pass safety audit");
        assert!(audit.executable_objects >= 4);
        assert!(audit.min_reserve >= 2, "every executable TJS2 object must have reserve >= 2, got {}", audit.min_reserve);
        let disasm = crate::tjs2::disassemble(&bc).unwrap();
        assert!(disasm.contains("\"(anonymous)\""), "anonymous expr should keep (anonymous) name:\n{disasm}");
        // 刻意构造 reserve=0 的错误反汇编，确认 validate_bytecode 能精准拦截。
        let broken_asm = ".tjs2 100\ntoplevel @0 \"startup.tjs\" reserve=0 frame=2\n        cl %0\n        ret\n";
        let broken_bc = crate::tjs2::assemble(broken_asm).unwrap();
        let err = crate::tjs2::validate_bytecode(&broken_bc).unwrap_err();
        assert!(format!("{err:#}").contains("reserve=0"), "{err:#}");
    }
}
