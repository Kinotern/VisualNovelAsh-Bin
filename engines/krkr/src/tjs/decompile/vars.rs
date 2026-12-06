//! 变量的声明、起名；走语法树。

use super::*;

/// 给局部变量加声明：第一次赋值的地方。
pub(super) fn declare(list: &mut [(usize, Stmt)], args: usize) -> Result<()> {
    let mut scopes: Vec<BTreeSet<usize>> = vec![(0..args).collect()];
    for (_, s) in list.iter_mut() {
        declare_stmt(s, &mut scopes)?;
    }
    Ok(())
}

pub(super) fn known(scopes: &[BTreeSet<usize>], n: usize) -> bool {
    scopes.iter().any(|s| s.contains(&n))
}

/// 逗号连起来的几个变量赋值。
pub(super) fn chained(e: &Expr, out: &mut Vec<(usize, Expr)>) -> bool {
    match e {
        Expr::Comma(a, b) => chained(a, out) && chained(b, out),
        Expr::Assign(None, l, r) => match l.as_ref() {
            Expr::Symbol(n) => slot_of(n).map(|n| out.push((n, (**r).clone()))).is_some(),
            _ => false,
        },
        _ => false,
    }
}

/// 式子里用到的变量都要声明过。
pub(super) fn check(e: &Expr, scopes: &[BTreeSet<usize>]) -> Result<()> {
    let mut bad = None;
    e.each(&mut |e| {
        if let Expr::Symbol(s) = e
            && let Some(n) = slot_of(s)
            && !known(scopes, n)
        {
            bad = Some(n);
        }
    });
    match bad {
        Some(n) => bail!("{}", trf!("变量 {n} 还没有声明就用了", "variable {n} is used before it is declared")),
        None => Ok(()),
    }
}

pub(super) fn block(list: &mut [Stmt], scopes: &mut Vec<BTreeSet<usize>>) -> Result<()> {
    scopes.push(BTreeSet::new());
    let r = list.iter_mut().try_for_each(|s| declare_stmt(s, scopes));
    scopes.pop();
    r
}

pub(super) fn declare_stmt(s: &mut Stmt, scopes: &mut Vec<BTreeSet<usize>>) -> Result<()> {
    let add = |scopes: &mut Vec<BTreeSet<usize>>, n: usize| {
        if let Some(s) = scopes.last_mut() {
            s.insert(n);
        }
    };
    match s {
        Stmt::Expr(e) => {
            if let Expr::Assign(None, l, r) = e
                && let Expr::Symbol(name) = l.as_ref()
                && let Some(n) = slot_of(name)
                && !known(scopes, n)
            {
                check(r, scopes)?;
                add(scopes, n);
                let (name, r) = (name.clone(), (**r).clone());
                *s = Stmt::Var(vec![(name, Some(r))]);
                return Ok(());
            }
            if let Expr::Comma(a, b) = e
                && let Expr::Assign(None, l, r) = b.as_ref()
                && let Expr::Symbol(name) = l.as_ref()
                && let Some(n) = slot_of(name)
                && !known(scopes, n)
            {
                check(a, scopes)?;
                check(r, scopes)?;
                add(scopes, n);
                *s = Stmt::Var(vec![(name.clone(), Some(comma(a, r)))]);
                return Ok(());
            }
            check(e, scopes)
        }
        Stmt::Var(list) => {
            for (name, e) in list {
                if let Some(e) = e {
                    check(e, scopes)?;
                }
                if let Some(n) = slot_of(name) {
                    add(scopes, n);
                }
            }
            Ok(())
        }
        Stmt::Function(f) => {
            if let Some(n) = f.name.as_deref().and_then(slot_of) {
                add(scopes, n);
            }
            Ok(())
        }
        Stmt::Block(b) => block(b, scopes),
        Stmt::If(c, a, b) => {
            check(c, scopes)?;
            declare_stmt(a, scopes)?;
            b.iter_mut().try_for_each(|b| declare_stmt(b, scopes))
        }
        Stmt::While(c, b) => {
            check(c, scopes)?;
            declare_stmt(b, scopes)
        }
        Stmt::DoWhile(b, c) => {
            declare_stmt(b, scopes)?;
            check(c, scopes)
        }
        Stmt::For(a, c, p, b) => {
            scopes.push(BTreeSet::new());
            let r = (|| {
                if let Some(a) = a {
                    // `i = 0, n = 1`：都是新的就是声明。
                    let mut parts = Vec::new();
                    if let Stmt::Expr(e) = a.as_ref()
                        && chained(e, &mut parts)
                        && parts.len() > 1
                        && parts.iter().all(|(n, _)| !known(scopes, *n))
                    {
                        **a = Stmt::Var(parts.into_iter().map(|(n, e)| (slot_name(n), Some(e))).collect());
                    }
                    declare_stmt(a, scopes)?;
                }
                c.iter().chain(p.iter()).try_for_each(|e| check(e, scopes))?;
                declare_stmt(b, scopes)
            })();
            scopes.pop();
            r
        }
        Stmt::Switch(e, b) => {
            check(e, scopes)?;
            scopes.push(BTreeSet::new());
            let mut r = Ok(());
            for s in b {
                if let Stmt::Case(c) = s {
                    if let Some(l) = scopes.last_mut() {
                        l.clear();
                    }
                    if let Some(c) = c {
                        r = r.and_then(|()| check(c, scopes));
                    }
                } else {
                    r = r.and_then(|()| declare_stmt(s, scopes));
                }
            }
            scopes.pop();
            r
        }
        Stmt::With(e, b) => {
            check(e, scopes)?;
            scopes.push(BTreeSet::new());
            let r = declare_stmt(b, scopes);
            scopes.pop();
            r
        }
        Stmt::Try(a, n, b) => {
            declare_stmt(a, scopes)?;
            scopes.push(n.as_deref().and_then(slot_of).into_iter().collect());
            let r = declare_stmt(b, scopes);
            scopes.pop();
            r
        }
        Stmt::Throw(e) | Stmt::Return(Some(e)) => check(e, scopes),
        _ => Ok(()),
    }
}

/// 变量起名：参数 `arg0`，变量 `v0`，函数用自己的名字；避开函数里用到的别的名字。
pub(super) struct Namer<'f> {
    pub(super) file: &'f File<'f>,
    /// 函数里用到的别的名字。
    pub(super) used: BTreeSet<String>,
    pub(super) args: usize,
    /// 各层的变量：（编号，名字）。
    pub(super) scopes: Vec<Vec<(usize, String)>>,
}

impl<'f> Namer<'f> {
    pub(super) fn new(file: &'f File<'f>, params: &[Param], rest: Option<&Collapse>, body: &[Stmt]) -> Self {
        let mut used: BTreeSet<String> = BTreeSet::new();
        for s in body {
            let mut s = s.clone();
            walk(&mut s, &mut |n| match n {
                Walk::Expr(Expr::Symbol(s)) if slot_of(s).is_none() => {
                    used.insert(s.clone());
                }
                Walk::Stmt(Stmt::Function(f)) => used.extend(f.object.and_then(|k| file.bodies.get(k)).map(|b| b.name.clone())),
                _ => {}
            });
        }
        for d in params.iter().filter_map(|p| p.default.as_ref()) {
            d.each(&mut |e| {
                if let Expr::Symbol(s) = e
                    && slot_of(s).is_none()
                {
                    used.insert(s.clone());
                }
            });
        }
        let args = params.len() + usize::from(matches!(rest, Some(Collapse::Named(_))));
        let mut namer = Self { file, used, args, scopes: vec![Vec::new()] };
        for n in 0..args {
            namer.add(n, None);
        }
        namer
    }

    /// 声明一个变量；`own` 是指定的名字。
    pub(super) fn add(&mut self, n: usize, own: Option<String>) -> String {
        let known = self.scopes.last().and_then(|s| s.iter().find(|x| x.0 == n)).map(|x| x.1.clone());
        if let Some(name) = known {
            return name;
        }
        let mut name = own.clone().unwrap_or_else(|| if n < self.args { format!("arg{n}") } else { format!("v{}", n - self.args) });
        while own.is_none() && self.used.contains(&name) {
            name.push('_');
        }
        if let Some(s) = self.scopes.last_mut() {
            s.push((n, name.clone()));
        }
        name
    }

    pub(super) fn shown(&self, s: &str) -> String {
        match slot_of(s) {
            Some(n) => self.scopes.iter().rev().flatten().find(|x| x.0 == n).map_or_else(|| format!("v{n}"), |x| x.1.clone()),
            None => s.to_owned(),
        }
    }

    pub(super) fn expr(&self, e: &mut Expr) {
        each_mut(e, &mut |e| {
            if let Expr::Symbol(s) = e {
                *s = self.shown(s);
            }
        });
    }

    pub(super) fn declare(&mut self, s: &mut String, own: Option<String>) {
        if let Some(n) = slot_of(s) {
            *s = self.add(n, own);
        }
    }

    pub(super) fn own(&self, f: &Function) -> Option<String> {
        f.object.and_then(|k| self.file.bodies.get(k)).map(|b| b.name.clone())
    }

    /// 一层里的语句。后面同一层有同一个变量的函数声明的，变量就用函数的名字。
    pub(super) fn list(&mut self, list: &mut [Stmt]) {
        for i in 0..list.len() {
            let mut later: Vec<(usize, String)> = Vec::new();
            for s in list.get(i + 1..).unwrap_or_default() {
                if let Stmt::Function(f) = s
                    && let Some(n) = f.name.as_deref().and_then(slot_of)
                {
                    later.extend(self.own(f).map(|x| (n, x)));
                }
            }
            if let Some(s) = list.get_mut(i) {
                self.stmt(s, &later);
            }
        }
    }

    pub(super) fn block(&mut self, list: &mut [Stmt]) {
        self.scopes.push(Vec::new());
        self.list(list);
        self.scopes.pop();
    }

    pub(super) fn inner(&mut self, s: &mut Stmt) {
        self.scopes.push(Vec::new());
        self.stmt(s, &[]);
        self.scopes.pop();
    }

    pub(super) fn stmt(&mut self, s: &mut Stmt, later: &[(usize, String)]) {
        match s {
            Stmt::Expr(e) | Stmt::Throw(e) | Stmt::Return(Some(e)) | Stmt::Case(Some(e)) => self.expr(e),
            Stmt::Var(l) => {
                for (n, e) in l {
                    if let Some(e) = e {
                        self.expr(e);
                    }
                    let own = later.iter().find(|x| slot_of(n) == Some(x.0)).map(|x| x.1.clone());
                    self.declare(n, own);
                }
            }
            Stmt::Function(f) => {
                let own = self.own(f);
                if let Some(n) = &mut f.name {
                    self.declare(n, own);
                }
            }
            Stmt::Block(b) => self.block(b),
            Stmt::If(c, a, b) => {
                self.expr(c);
                self.inner(a);
                if let Some(b) = b {
                    self.inner(b);
                }
            }
            Stmt::While(c, b) | Stmt::With(c, b) => {
                self.expr(c);
                self.inner(b);
            }
            Stmt::DoWhile(b, c) => {
                self.inner(b);
                self.expr(c);
            }
            Stmt::For(a, c, p, b) => {
                self.scopes.push(Vec::new());
                if let Some(a) = a {
                    self.stmt(a, &[]);
                }
                c.iter_mut().chain(p.iter_mut()).for_each(|e| self.expr(e));
                self.inner(b);
                self.scopes.pop();
            }
            Stmt::Switch(e, b) => {
                self.expr(e);
                // 每个 case 一层。
                self.scopes.push(Vec::new());
                let mut from = 0;
                for i in 0..=b.len() {
                    if i == b.len() || matches!(b.get(i), Some(Stmt::Case(_))) {
                        if let Some(part) = b.get_mut(from..i) {
                            self.block(part);
                        }
                        from = i;
                    }
                }
                self.scopes.pop();
            }
            Stmt::Try(a, n, b) => {
                self.inner(a);
                self.scopes.push(Vec::new());
                if let Some(n) = n {
                    self.declare(n, None);
                }
                self.stmt(b, &[]);
                self.scopes.pop();
            }
            _ => {}
        }
    }
}

/// 每个式子（先里后外），不进函数。
pub(crate) fn each_mut(e: &mut Expr, f: &mut dyn FnMut(&mut Expr)) {
    match e {
        Expr::Array(l) => l.iter_mut().flatten().for_each(|e| each_mut(e, f)),
        Expr::ConstArray(l) => l.iter_mut().for_each(|e| each_mut(e, f)),
        Expr::Dict(l) | Expr::ConstDict(l) => l.iter_mut().for_each(|(k, v)| {
            each_mut(k, f);
            each_mut(v, f);
        }),
        Expr::Unary(_, a) | Expr::Member(a, _) => each_mut(a, f),
        Expr::Binary(_, a, b) | Expr::Assign(_, a, b) | Expr::Swap(a, b) | Expr::Comma(a, b) | Expr::If(a, b) | Expr::Index(a, b) => {
            each_mut(a, f);
            each_mut(b, f);
        }
        Expr::Cond(a, b, c) => {
            each_mut(a, f);
            each_mut(b, f);
            each_mut(c, f);
        }
        Expr::Call(c, a) | Expr::New(c, a) => {
            each_mut(c, f);
            if let Args::List(l) = a {
                for a in l {
                    if let Arg::Plain(Some(e)) | Arg::Expand(Some(e)) = a {
                        each_mut(e, f);
                    }
                }
            }
        }
        _ => {}
    }
    f(e);
}

/// 走到的一处。
pub(crate) enum Walk<'e> {
    Expr(&'e mut Expr),
    Stmt(&'e mut Stmt),
}

/// 每条语句、每个式子，不进函数。
pub(crate) fn walk(s: &mut Stmt, f: &mut dyn FnMut(Walk<'_>)) {
    f(Walk::Stmt(s));
    let expr = |e: &mut Expr, f: &mut dyn FnMut(Walk<'_>)| each_mut(e, &mut |e| f(Walk::Expr(e)));
    match s {
        Stmt::Expr(e) | Stmt::Throw(e) | Stmt::Return(Some(e)) | Stmt::Case(Some(e)) => expr(e, f),
        Stmt::Var(l) => l.iter_mut().filter_map(|v| v.1.as_mut()).for_each(|e| expr(e, f)),
        Stmt::Block(b) => b.iter_mut().for_each(|s| walk(s, f)),
        Stmt::If(c, a, b) => {
            expr(c, f);
            walk(a, f);
            if let Some(b) = b {
                walk(b, f);
            }
        }
        Stmt::While(c, b) | Stmt::DoWhile(b, c) | Stmt::With(c, b) => {
            expr(c, f);
            walk(b, f);
        }
        Stmt::For(a, c, p, b) => {
            if let Some(a) = a {
                walk(a, f);
            }
            c.iter_mut().chain(p.iter_mut()).for_each(|e| expr(e, f));
            walk(b, f);
        }
        Stmt::Switch(e, b) => {
            expr(e, f);
            b.iter_mut().for_each(|s| walk(s, f));
        }
        Stmt::Try(a, _, b) => {
            walk(a, f);
            walk(b, f);
        }
        _ => {}
    }
}

/// `global.父类.方法(…)` 写成 `super.方法(…)`：构造函数调用父类的构造函数、调用同名的方法。
pub(super) fn supers(list: &mut [Stmt], base: &str, owner: &str) {
    for s in list {
        walk(s, &mut |n| {
            if let Walk::Expr(Expr::Call(c, _)) = n
                && let Expr::Member(o, n) = c.as_mut()
                && (n == base || n == owner)
                && matches!(o.as_ref(), Expr::Member(g, b) if **g == Expr::Global && b == base)
            {
                **o = Expr::Super;
            }
        });
    }
}
