//! TJS2 字节码 → 语法树。每个函数反编译完都用 [`super::compile`] 编回去，和原来的指令逐条相同才算数，否则报错。
//!
//! 办法：先算寄存器和标志的活跃范围，一条语句到没有活着的临时寄存器为止；条件跳转连成的图归并成 `&&`、`||`、`?:`；
//! 编译器会把跳到跳转上的接着跳，找跳转原来的目标时按这个规则逐个试，编得回去的就是。

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use anyhow::{Context, Result, bail, ensure};

mod expr;
mod live;
mod scope;
mod stmt;
#[cfg(test)]
mod tests;
mod vars;

use super::ast::*;
use super::compile::{self, ARITH, CallArgs, Ins, Kind, Konst, Operand, Piece, Place, Source, thread};
use crate::tjs2::{self, Body};
use expr::*;
use live::*;
use scope::*;
use stmt::*;
use vars::*;
pub(crate) use vars::{Walk, each_mut, walk};

/// 字节码 → 源码的语法树。
pub fn decompile(bytes: &[u8]) -> Result<Vec<Stmt>> {
    run_on_big_stack(|| tree_with(bytes, true, None))
}

/// 字节码 → 源码。
pub fn source(bytes: &[u8]) -> Result<String> {
    run_on_big_stack(|| Ok(super::print::script(&tree_with(bytes, true, None)?)))
}

/// 静态分析用快速反编译：跳过起名后的二次编译回验，支持任务取消。
pub(crate) fn decompile_for_analysis(bytes: &[u8], cancel: Option<&vnab_core::Task>) -> Result<Vec<Stmt>> {
    run_on_big_stack(|| tree_with(bytes, false, cancel))
}

thread_local! {
    static ON_BIG_STACK: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

static POOL: std::sync::OnceLock<std::result::Result<rayon::ThreadPool, String>> = std::sync::OnceLock::new();

fn big_stack_pool() -> Result<&'static rayon::ThreadPool> {
    let pool = POOL.get_or_init(|| {
        let threads = std::thread::available_parallelism().map(std::num::NonZeroUsize::get).unwrap_or(4).clamp(2, 8);
        rayon::ThreadPoolBuilder::new()
            .num_threads(threads)
            .stack_size(STACK)
            .thread_name(|i| format!("vnab-tjs-{i}"))
            .start_handler(|_| ON_BIG_STACK.with(|flag| flag.set(true)))
            .build()
            .map_err(|e| format!("{e:#}"))
    });
    pool.as_ref().map_err(|e| anyhow::anyhow!("{}", trf!("无法创建反编译线程池：{e}", "cannot create decompiler thread pool: {e}")))
}

/// 当前线程是否已经位于大栈反编译线程池内。
pub(crate) fn on_big_stack() -> bool {
    ON_BIG_STACK.with(std::cell::Cell::get)
}

/// 递归较深时在复用的大栈线程池上执行；已在池线程内则直接内联执行，避免每次新建 OS 线程。
///
/// 若当前线程属于另一 Rayon 线程池（例如 `-j 1` 或全局并行遍历），不直接调用 `pool.install`：
/// rayon 的 `in_worker_cross` 会在等待期间让当前线程重入窃取外层池任务，一旦外层持锁或等待同一惰性初始化就会自死锁。
/// 改经普通作用域线程桥接 `install`，使其走 `in_worker_cold` 纯阻塞等待，彻底阻断跨池重入窃取。
pub(crate) fn run_on_big_stack<T: Send>(f: impl FnOnce() -> Result<T> + Send) -> Result<T> {
    if on_big_stack() {
        return f();
    }
    let zh = vnab_core::i18n::zh();
    let pool = big_stack_pool()?;
    if rayon::current_thread_index().is_some() {
        return std::thread::scope(|s| {
            let handle = std::thread::Builder::new()
                .name("vnab-tjs-bridge".into())
                .spawn_scoped(s, || pool.install(|| vnab_core::i18n::with_zh(zh, f)))
                .context(tr!("无法创建反编译桥接线程", "cannot spawn decompiler bridge thread"))?;
            match handle.join() {
                Ok(r) => r,
                Err(_) => bail!("{}", tr!("反编译中断了", "decompilation aborted")),
            }
        });
    }
    pool.install(|| vnab_core::i18n::with_zh(zh, f))
}

fn tree_with(bytes: &[u8], verify_named: bool, cancel: Option<&vnab_core::Task>) -> Result<Vec<Stmt>> {
    if let Some(t) = cancel {
        t.check()?;
    }
    let (top, bodies) = tjs2::bodies(bytes)?;
    let f = File { bodies: &bodies, deep: true, verify_named, cancel, open: RefCell::default(), used: RefCell::default() };
    let list = f.top(top)?;
    let used = f.used.borrow();
    if let Some(k) = (0..bodies.len()).find(|k| !used.contains(k)) {
        bail!("{}", trf!("对象 {} 没有地方用到", "object {} is not used anywhere", f.label(k)));
    }
    Ok(list)
}

const STACK: usize = 32 << 20;

/// 局部变量在语法树里的临时写法。
fn slot_name(n: usize) -> String {
    format!("\u{1}{n}")
}

fn slot_of(s: &str) -> Option<usize> {
    s.strip_prefix('\u{1}')?.parse().ok()
}

struct File<'a> {
    bodies: &'a [Body],
    /// 里面的函数也反编译（不的话只留个空壳）。
    deep: bool,
    /// 起名后是否再编译核对一次（`decompile`/`source` 开启，静态分析跳过以省去重复编译）。
    verify_named: bool,
    /// 可选任务取消句柄（`None` 表示不可取消）。
    cancel: Option<&'a vnab_core::Task>,
    /// 正在反编译的对象。
    open: RefCell<Vec<usize>>,
    /// 用到过的对象。
    used: RefCell<BTreeSet<usize>>,
}

/// 类里的函数：父类。
#[derive(Clone, Copy, Default)]
struct Around<'a> {
    base: Option<&'a Expr>,
}

impl<'a> File<'a> {
    fn check_cancel(&self) -> Result<()> {
        if let Some(t) = self.cancel {
            t.check()?;
        }
        Ok(())
    }

    fn body(&self, i: usize) -> Result<&'a Body> {
        self.bodies.get(i).context(tr!("对象序号越界", "object index out of range"))
    }

    fn label(&self, i: usize) -> String {
        self.bodies.get(i).map_or_else(String::new, |b| format!("@{i} {}", b.name))
    }

    /// 顶层。
    fn top(&self, i: usize) -> Result<Vec<Stmt>> {
        self.check_cancel()?;
        let b = self.body(i)?;
        // 开头的登记：函数、类、属性。
        let mut at = 0;
        let mut list = Vec::new();
        while let Some((object, n)) = registration(&b.ins, at) {
            list.push(object);
            at += n;
        }
        if !list.is_empty() {
            ensure!(b.ins.get(at).is_some_and(|x| x.op == "cl"), "{}", tr!("登记后面应当是 cl", "expected cl after the registrations"));
            at += 1;
        }
        let shells = self.children(i)?;
        ensure!(
            shells.iter().map(|x| x.0).collect::<BTreeSet<_>>() == list.iter().copied().collect::<BTreeSet<_>>(),
            "{}",
            tr!("顶层登记的和写在顶层的不匹配", "the registrations do not match the top level objects")
        );
        let mut decls: Vec<(usize, Stmt)> = Vec::new();
        for (n, object) in list.iter().enumerate() {
            let place = b.defines.as_ref().and_then(|d| d.get(n)).map_or(at, |d| d.0);
            decls.extend(shells.iter().find(|x| x.0 == *object).map(|x| (place, x.1.clone())));
        }
        let mut body = self
            .finish(i, Kind::Top, at, &[], None, &[], None, |list| {
                let mut out: Vec<(usize, Stmt)> = Vec::new();
                let mut decls = decls.clone().into_iter().peekable();
                for (from, s) in list {
                    while let Some(d) = decls.next_if(|d| d.0 <= from) {
                        out.push(d);
                    }
                    out.push((from, s));
                }
                out.extend(decls);
                out.into_iter().map(|x| x.1).collect()
            })
            .with_context(|| self.label(i))?;
        Namer::new(self, &[], None, &body).list(&mut body);
        if self.verify_named {
            let source = Source { kind: Kind::Top, name: &b.name, params: &[], rest: None, body: &body, extends: &[], base: None };
            named(&b.ins, &source)?;
        }
        self.members(&mut body, Around::default())?;
        self.fill(&mut body)?;
        Ok(body)
    }

    fn function(&self, i: usize, around: Around<'_>) -> Result<Function> {
        self.check_cancel()?;
        let b = self.body(i)?;
        self.function_inner(i, b, around).with_context(|| self.label(i))
    }

    fn function_inner(&self, i: usize, b: &'a Body, around: Around<'_>) -> Result<Function> {
        let kind = if b.kind == 2 { Kind::Expr } else { Kind::Function };
        ensure!(matches!(b.kind, 1 | 2), "{}", trf!("不是函数（种类 {}）", "not a function (kind {})", b.kind));
        let collapse = usize::try_from(b.collapse).ok();
        let rest = match collapse {
            Some(n) => {
                ensure!(n == b.args, "{}", tr!("收集参数的位置不对", "bad collapse base"));
                Some(Collapse::Named(slot_name(n)))
            }
            None if b.unnamed > 0 => Some(Collapse::Unnamed),
            None => None,
        };
        let (defaults, at) = self.defaults(i, b)?;
        let params: Vec<Param> = (0..b.args).map(|n| Param { name: slot_name(n), default: defaults.get(&n).cloned() }).collect();
        let (params, rest, body) = self.solve(i, kind, at, params, rest, around)?;
        Ok(Function { name: (b.kind == 1).then(|| b.name.clone()), params, rest, body, object: Some(i) })
    }

    /// 参数的缺省值：`cdeq 参数, %0`、`jnf`、式子、`cp 参数`。
    fn defaults(&self, i: usize, b: &Body) -> Result<(HashMap<usize, Expr>, usize)> {
        let mut out = HashMap::new();
        let mut at = 0;
        let mut from = 0;
        while let (Some(a), Some(j)) = (b.ins.get(at), b.ins.get(at + 1)) {
            let ("cdeq", [Operand::Reg(r), Operand::Reg(0)]) = (a.op, a.args.as_slice()) else { break };
            let n = usize::try_from(-3 - *r).unwrap_or(usize::MAX);
            let ("jnf", [Operand::Target(end)]) = (j.op, j.args.as_slice()) else { break };
            if n < from || n >= b.args || *end <= at + 2 || *end > b.ins.len() {
                break;
            }
            // 最后一条是 cp 参数。跳转可能接着跳了：从这里往后找。
            let is_copy = |k: usize| b.ins.get(k).is_some_and(|x| x.op == "cp" && x.args.first() == Some(&Operand::Reg(*r)));
            let Some(stop) = (at + 2..b.ins.len()).find(|&k| is_copy(k)) else { break };
            if thread(&b.ins, "jnf", stop + 1) != *end {
                break;
            }
            let flow = Flow::new(self, i, &b.ins, true);
            let cx = Cx::new();
            let mut st = St::from(at + 2);
            let Ok(()) = flow.value(&cx, &mut st, at + 2, stop) else { break };
            let Some(Operand::Reg(v)) = b.ins.get(stop).and_then(|x| x.args.get(1)) else { break };
            let e = flow.read(&cx, &st, *v)?;
            if first_use(&Stmt::Expr(e.clone()), n).is_some() {
                break;
            }
            out.insert(n, e);
            from = n + 1;
            at = stop + 1;
        }
        Ok((out, at))
    }

    fn property(&self, i: usize, around: Around<'_>) -> Result<Property> {
        self.check_cancel()?;
        let b = self.body(i)?;
        self.used.borrow_mut().insert(i);
        let get = |k: i32| usize::try_from(k).ok();
        let one = |k: usize, kind: Kind, params: Vec<Param>| -> Result<(Vec<Param>, Vec<Stmt>)> {
            let (p, _, body) = self.solve(k, kind, 0, params, None, around).with_context(|| self.label(i))?;
            Ok((p, body))
        };
        let mut setter = None;
        if let Some(k) = get(b.setter) {
            let (p, body) = one(k, Kind::Setter, vec![Param { name: slot_name(0), default: None }])?;
            setter = Some((p.into_iter().next().map(|p| p.name).unwrap_or_default(), body));
        }
        let getter = get(b.getter).map(|k| one(k, Kind::Getter, Vec::new()).map(|x| x.1)).transpose()?;
        ensure!(setter.is_some() || getter.is_some(), "{}", trf!("{} 没有 getter、setter", "{} has no getter or setter", self.label(i)));
        let setter_first = matches!((get(b.setter), get(b.getter)), (Some(s), Some(g)) if s < g);
        Ok(Property { name: b.name.clone(), setter, getter, setter_first, object: Some(i) })
    }

    fn class(&self, i: usize) -> Result<Class> {
        self.check_cancel()?;
        self.class_inner(i).with_context(|| self.label(i))
    }

    fn class_inner(&self, i: usize) -> Result<Class> {
        let b = self.body(i)?;
        let head = [("const", 2), ("addci", 2), ("cl", 1)];
        ensure!(
            head.iter().zip(&b.ins).all(|(h, x)| h.0 == x.op && h.1 == x.args.len()) && b.ins.len() > 3,
            "{}",
            tr!("无法识别的类开头", "unknown class prologue")
        );
        let mut at = 3;
        let mut extends = Vec::new();
        let register = b.ins.iter().position(|x| x.op == "regmember").context(tr!("类里没有 regmember", "no regmember in the class"))?;
        while at < register {
            let end = (at..register).find(|&k| b.ins.get(k).is_some_and(|x| x.op == "call")).context(tr!("无法识别的父类", "unknown super class"))?;
            let ok = matches!((b.ins.get(end - 1), b.ins.get(end)), (Some(c), Some(k))
                if c.op == "chgthis" && c.args.get(1) == Some(&Operand::Reg(-1)) && k.args.first() == Some(&Operand::Reg(0)) && k.args.get(1) == c.args.first());
            ensure!(ok, "{}", tr!("无法识别的父类", "unknown super class"));
            let flow = Flow::new(self, i, &b.ins, true);
            let cx = Cx::new();
            let mut st = St::from(at);
            flow.value(&cx, &mut st, at, end - 1)?;
            let Some(Operand::Reg(r)) = b.ins.get(end - 1).and_then(|x| x.args.first()) else {
                bail!("{}", tr!("无法识别的父类", "unknown super class"))
            };
            extends.push(flow.read(&cx, &st, *r)?);
            at = end + 1;
        }
        at = register + 1;
        // 有几个父类的不能写 super。
        let around = Around { base: extends.first().filter(|_| extends.len() == 1) };
        // 取父类的对象：要和父类的式子对得上。
        for (k, x) in self.bodies.iter().enumerate().filter(|(_, x)| x.kind == 7 && usize::try_from(x.parent) == Ok(i)) {
            let source = Source { kind: Kind::Super, name: &x.name, params: &[], rest: None, body: &[], extends: &extends, base: None };
            if let Some(d) = differ(&x.ins, &compile::compile(&source)?) {
                bail!("{}", trf!("取父类的对象不匹配：{d}", "the super class getter does not match: {d}"));
            }
            self.used.borrow_mut().insert(k);
        }
        let members = self.children(i)?;
        let mut body = self.finish(i, Kind::Class, at, &[], None, &extends, None, |list| insert(list, &members))?;
        Namer::new(self, &[], None, &body).list(&mut body);
        if self.verify_named {
            let source = Source { kind: Kind::Class, name: &b.name, params: &[], rest: None, body: &body, extends: &extends, base: None };
            named(&b.ins, &source)?;
        }
        self.members(&mut body, around)?;
        self.fill(&mut body)?;
        Ok(Class { name: b.name.clone(), extends, body, object: Some(i) })
    }

    /// 函数体：反编译、声明变量、起名、编回去核对。
    fn solve(
        &self, i: usize, kind: Kind, at: usize, params: Vec<Param>, rest: Option<Collapse>, around: Around<'_>,
    ) -> Result<(Vec<Param>, Option<Collapse>, Vec<Stmt>)> {
        {
            let mut open = self.open.borrow_mut();
            ensure!(!open.contains(&i), "{}", tr!("函数里有自己", "a function contains itself"));
            open.push(i);
        }
        let r = self.solve_inner(i, kind, at, params, rest, around);
        self.open.borrow_mut().pop();
        r
    }

    fn solve_inner(
        &self, i: usize, kind: Kind, at: usize, mut params: Vec<Param>, mut rest: Option<Collapse>, around: Around<'_>,
    ) -> Result<(Vec<Param>, Option<Collapse>, Vec<Stmt>)> {
        let others = self.children(i)?;
        let mut body = self.finish(i, kind, at, &params, rest.as_ref(), &[], around.base, |list| insert(list, &others))?;
        let mut names = Namer::new(self, &params, rest.as_ref(), &body);
        for p in &mut params {
            p.name = names.shown(&p.name);
            if let Some(d) = &mut p.default {
                names.expr(d);
            }
        }
        if let Some(Collapse::Named(n)) = &mut rest {
            *n = names.shown(n);
        }
        names.list(&mut body);
        let owner = self.body(i)?.name.clone();
        if let Some(Expr::Symbol(base)) = around.base {
            supers(&mut body, base, &owner);
        }
        if self.verify_named {
            // 起了名再核对一次。
            let source = Source { kind, name: &owner, params: &params, rest: rest.as_ref(), body: &body, extends: &[], base: around.base };
            named(&self.body(i)?.ins, &source)?;
        }
        self.fill(&mut body)?;
        for p in &mut params {
            if let Some(d) = &mut p.default {
                self.fill_expr(d)?;
            }
        }
        Ok((params, rest, body))
    }

    /// 写在这个对象里、没有指令登记的声明（先放空壳）：按先后。
    fn children(&self, i: usize) -> Result<Vec<(usize, Stmt)>> {
        let mut out = Vec::new();
        for (k, x) in self.bodies.iter().enumerate() {
            if usize::try_from(x.parent) != Ok(i) || k == i {
                continue;
            }
            // 写在函数、类里的登记在自己身上。
            let member = matches!(self.body(i)?.kind, 1 | 6) && matches!(x.kind, 1 | 3 | 6);
            ensure!(
                x.properties.len() == usize::from(member) && x.properties.iter().all(|p| p.0 == x.name && p.1 == k),
                "{}",
                trf!("{} 的成员表不对", "bad member table of {}", self.label(k))
            );
            let name = x.name.clone();
            let shell = match x.kind {
                1 => Stmt::Function(Function { name: Some(name), params: Vec::new(), rest: None, body: Vec::new(), object: Some(k) }),
                3 => Stmt::Property(Property { name, setter: None, getter: None, setter_first: false, object: Some(k) }),
                6 => Stmt::Class(Class { name, extends: Vec::new(), body: Vec::new(), object: Some(k) }),
                _ => continue,
            };
            out.push((k, shell));
        }
        Ok(out)
    }

    /// 填上空壳的声明。
    fn members(&self, list: &mut [Stmt], around: Around<'_>) -> Result<()> {
        for s in list.iter_mut().filter(|_| self.deep) {
            match s {
                Stmt::Function(Function { object: Some(k), .. }) => *s = Stmt::Function(self.function(*k, around)?),
                Stmt::Property(Property { object: Some(k), .. }) => *s = Stmt::Property(self.property(*k, around)?),
                Stmt::Class(Class { object: Some(k), .. }) => *s = Stmt::Class(self.class(*k)?),
                _ => {}
            }
        }
        Ok(())
    }

    /// 里面的函数。
    fn fill(&self, list: &mut [Stmt]) -> Result<()> {
        if !self.deep {
            return Ok(());
        }
        let mut r = Ok(());
        for s in list {
            walk(s, &mut |n| match n {
                Walk::Expr(e) => {
                    if r.is_ok() {
                        r = self.fill_one(e);
                    }
                }
                Walk::Stmt(Stmt::Function(f)) => {
                    if let Some(k) = f.object
                        && r.is_ok()
                        && f.body.is_empty()
                    {
                        match self.function(k, Around::default()) {
                            Ok(x) => *f = x,
                            Err(e) => r = Err(e),
                        }
                    }
                }
                Walk::Stmt(Stmt::Property(p)) => {
                    if let Some(k) = p.object
                        && r.is_ok()
                        && p.getter.is_none()
                        && p.setter.is_none()
                    {
                        match self.property(k, Around::default()) {
                            Ok(x) => *p = x,
                            Err(e) => r = Err(e),
                        }
                    }
                }
                Walk::Stmt(Stmt::Class(c)) => {
                    if let Some(k) = c.object
                        && r.is_ok()
                        && c.body.is_empty()
                    {
                        match self.class(k) {
                            Ok(x) => *c = x,
                            Err(e) => r = Err(e),
                        }
                    }
                }
                Walk::Stmt(_) => {}
            });
        }
        r
    }

    fn fill_expr(&self, e: &mut Expr) -> Result<()> {
        if !self.deep {
            return Ok(());
        }
        let mut r = Ok(());
        each_mut(e, &mut |e| {
            if r.is_ok() {
                r = self.fill_one(e);
            }
        });
        r
    }

    fn fill_one(&self, e: &mut Expr) -> Result<()> {
        if let Expr::Func(f) = e
            && let Some(k) = f.object
        {
            **f = self.function(k, Around::default())?;
        }
        Ok(())
    }

    /// 几种写法挨个试，编回去一样的就是。
    #[allow(clippy::too_many_arguments)]
    fn finish(
        &self, i: usize, kind: Kind, at: usize, params: &[Param], rest: Option<&Collapse>, extends: &[Expr], base: Option<&Expr>,
        arrange: impl Fn(Vec<(usize, Stmt)>) -> Vec<Stmt>,
    ) -> Result<Vec<Stmt>> {
        self.check_cancel()?;
        self.used.borrow_mut().insert(i);
        let ins = self.body(i)?.ins.as_slice();
        let name = self.body(i)?.name.clone();
        let mut last = None;
        for pull in [true, false] {
            self.check_cancel()?;
            let flow = Flow::new(self, i, ins, pull);
            let r = flow.all(at).and_then(|list| {
                let count = params.len() + usize::from(matches!(rest, Some(Collapse::Named(_))));
                // 类和顶层的最外层不是局部变量。
                let mut list: Vec<(usize, Stmt)> = if matches!(kind, Kind::Top | Kind::Class) {
                    wrap(list)
                } else {
                    braces(flow.loops(list.into_iter().map(|x| x.1).collect())).into_iter().map(|s| (0, s)).collect()
                };
                if matches!(kind, Kind::Top | Kind::Class) {
                    list.iter_mut().for_each(|x| global_var(&mut x.1));
                }
                declare(&mut list, count)?;
                let body = arrange(list);
                let source = Source { kind, name: &name, params, rest, body: &body, extends, base };
                let again = compile::compile(&source)?;
                match differ(ins, &again) {
                    None => Ok(body),
                    Some(d) => bail!("{}", trf!("编回去不一样：{d}", "does not compile back: {d}")),
                }
            });
            match r {
                Ok(b) => return Ok(b),
                Err(e) if vnab_core::task::is_cancelled(&e) => return Err(e),
                Err(e) => last = Some(e),
            }
        }
        match last {
            Some(e) => Err(e),
            None => bail!("{}", tr!("反编译不了", "cannot decompile")),
        }
    }
}

/// 开头的一项登记：对象、几条指令。
fn registration(ins: &[Ins], at: usize) -> Option<(usize, usize)> {
    let first = ins.get(at).filter(|x| x.op == "const")?;
    let [Operand::Reg(1), Operand::Const(Konst::Object(o))] = first.args.as_slice() else { return None };
    let change = ins.get(at + 1).is_some_and(|x| x.op == "chgthis" && x.args == [Operand::Reg(1), Operand::Reg(-1)]);
    let n = at + 1 + usize::from(change);
    let set = ins.get(n).filter(|x| x.op == "spds")?;
    matches!(set.args.as_slice(), [Operand::Reg(-1), Operand::Const(Konst::Str(_)), Operand::Reg(1)]).then_some((*o, n + 1 - at))
}

/// 声明按对象的先后，插在用到更后面的对象的语句前面。
fn insert(list: Vec<(usize, Stmt)>, members: &[(usize, Stmt)]) -> Vec<Stmt> {
    let mut out = Vec::new();
    let mut used = BTreeSet::new();
    for (_, s) in &list {
        objects(s, &mut used);
    }
    let mut members = members.iter().filter(|m| !used.contains(&m.0)).cloned().peekable();
    for (_, s) in list {
        let mut own = BTreeSet::new();
        objects(&s, &mut own);
        if let Some(first) = own.first() {
            while let Some(m) = members.next_if(|m| m.0 < *first) {
                out.push(m.1);
            }
        }
        out.push(s);
    }
    out.extend(members.map(|m| m.1));
    out
}

/// 起了名再核对。
fn named(ins: &[Ins], source: &Source<'_>) -> Result<()> {
    if let Some(d) = differ(ins, &compile::compile(source)?) {
        bail!("{}", trf!("起名以后编回去不一样：{d}", "does not compile back after naming: {d}"));
    }
    Ok(())
}

/// 第一处不同。
fn differ(a: &[Ins], b: &[Ins]) -> Option<String> {
    let n = a.iter().zip(b).position(|(x, y)| x != y);
    match n {
        Some(n) => Some(format!("#{n} {:?} ≠ {:?}", a.get(n), b.get(n))),
        None if a.len() != b.len() => Some(format!("{} ≠ {}", a.len(), b.len())),
        None => None,
    }
}

/// 语句里用到的对象。
fn objects(s: &Stmt, out: &mut BTreeSet<usize>) {
    let mut s = s.clone();
    walk(&mut s, &mut |n| match n {
        Walk::Expr(Expr::Func(f)) => out.extend(f.object),
        Walk::Stmt(Stmt::Function(f)) => out.extend(f.object),
        _ => {}
    });
}
