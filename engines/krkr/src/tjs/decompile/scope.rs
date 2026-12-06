//! 变量的作用域：for 的声明、看不见的大括号。

use super::*;

/// 顶层、类里直接写的 `var`：`this` 的成员。
pub(super) fn global_var(s: &mut Stmt) {
    if let Stmt::Expr(Expr::Assign(None, l, v)) = s
        && let Expr::Unary(Unary::IgnoreProp, m) = l.as_ref()
        && let Expr::Member(o, n) = m.as_ref()
        && **o == Expr::This
    {
        let init = (**v != Expr::Void).then(|| (**v).clone());
        *s = Stmt::Var(vec![(n.clone(), init)]);
    }
}

/// 顶层、类里的局部变量是写在大括号里的：从第一次赋值包到最后一次用。
pub(super) fn wrap(list: Vec<(usize, Stmt)>) -> Vec<(usize, Stmt)> {
    let direct = |s: &Stmt| match s {
        Stmt::Var(l) => l.iter().any(|v| slot_of(&v.0).is_some()),
        s => first_slot(s).is_some(),
    };
    let Some(from) = list.iter().position(|x| direct(&x.1)) else { return list };
    let mut out = list;
    let place = out.get(from).map_or(0, |x| x.0);
    let mut rest = out.split_off(from).into_iter().collect::<std::collections::VecDeque<_>>();
    let mut inner = Vec::new();
    while let Some((_, s)) = rest.pop_front() {
        inner.push(s);
        // 后面不再用里面的变量了就结束。
        if freed(0, rest.iter().map(|x| &x.1)) {
            break;
        }
    }
    out.push((place, Stmt::Block(braces(inner))));
    out.extend(wrap(rest.into()));
    out
}

/// 给变量赋值的语句：哪个变量。
pub(super) fn first_slot(s: &Stmt) -> Option<usize> {
    match s {
        Stmt::Expr(Expr::Assign(None, l, _)) => match l.as_ref() {
            Expr::Symbol(n) => slot_of(n),
            _ => None,
        },
        _ => None,
    }
}

pub(super) fn has(e: &Expr, name: &str) -> bool {
    let mut yes = false;
    e.each(&mut |e| yes |= matches!(e, Expr::Symbol(x) if x == name));
    yes
}

/// 一处用到变量：读、赋值、声明。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Use {
    Read,
    Write,
    Fresh,
}

/// 后面的语句里，变量 `slot` 是不是不再用了（或者先被重新赋值）。
pub(super) fn freed<'s>(slot: usize, rest: impl Iterator<Item = &'s Stmt>) -> bool {
    for s in rest {
        match first_use(s, slot) {
            None => {}
            Some((n, _)) if n > slot => return false,
            Some((_, Use::Read)) => return false,
            Some((_, Use::Fresh)) => return true,
            Some((_, Use::Write)) if first_slot(s).is_some() => return true,
            // 里面一层的赋值可能是新的变量，也可能不是：看再后面。
            Some((_, Use::Write)) => {}
        }
    }
    true
}

/// 一条语句里第一处用到编号不小于 `slot` 的变量。
pub(super) fn first_use(s: &Stmt, slot: usize) -> Option<(usize, Use)> {
    let expr = |e: &Expr| {
        let mut found = None;
        e.each(&mut |e| {
            if let Expr::Symbol(n) = e
                && let Some(n) = slot_of(n)
                && n >= slot
                && found.is_none()
            {
                found = Some((n, Use::Read));
            }
        });
        found
    };
    let name = |n: &str, u: Use| slot_of(n).filter(|n| *n >= slot).map(|n| (n, u));
    let list = |b: &[Stmt]| b.iter().find_map(|s| first_use(s, slot));
    match s {
        Stmt::Expr(Expr::Assign(None, l, r)) if matches!(l.as_ref(), Expr::Symbol(_)) => {
            expr(r).or_else(|| if let Expr::Symbol(n) = l.as_ref() { name(n, Use::Write) } else { None })
        }
        Stmt::Expr(Expr::Comma(a, b)) if first_slot(&Stmt::Expr((**b).clone())).is_some() => {
            first_use(&Stmt::Expr((**a).clone()), slot).or_else(|| first_use(&Stmt::Expr((**b).clone()), slot))
        }
        Stmt::Expr(e) | Stmt::Throw(e) | Stmt::Return(Some(e)) | Stmt::Case(Some(e)) => expr(e),
        Stmt::Var(l) => l.iter().find_map(|(n, e)| e.as_ref().and_then(expr).or_else(|| name(n, Use::Fresh))),
        Stmt::Function(f) => f.name.as_deref().and_then(|n| name(n, Use::Fresh)),
        Stmt::Block(b) => list(b),
        Stmt::If(c, a, b) => expr(c).or_else(|| first_use(a, slot)).or_else(|| b.as_ref().and_then(|b| first_use(b, slot))),
        Stmt::While(c, b) | Stmt::With(c, b) => expr(c).or_else(|| first_use(b, slot)),
        Stmt::DoWhile(b, c) => first_use(b, slot).or_else(|| expr(c)),
        Stmt::For(a, c, p, b) => a
            .as_ref()
            .and_then(|a| first_use(a, slot))
            .or_else(|| c.as_ref().and_then(expr))
            .or_else(|| first_use(b, slot))
            .or_else(|| p.as_ref().and_then(expr)),
        Stmt::Switch(e, b) => expr(e).or_else(|| list(b)),
        Stmt::Try(a, n, b) => first_use(a, slot).or_else(|| n.as_deref().and_then(|n| name(n, Use::Fresh))).or_else(|| first_use(b, slot)),
        _ => None,
    }
}

pub(super) fn declared_slots(s: &Stmt, out: &mut BTreeSet<usize>) {
    let mut s = s.clone();
    walk(&mut s, &mut |n| match n {
        Walk::Stmt(Stmt::Var(l)) => out.extend(l.iter().filter_map(|v| slot_of(&v.0))),
        Walk::Stmt(Stmt::Function(f)) => out.extend(f.name.as_deref().and_then(slot_of)),
        Walk::Stmt(Stmt::Try(_, Some(n), _)) => out.extend(slot_of(n)),
        _ => {}
    });
}

/// 里面一层重新声明了外面已有的变量：外面那个是写在大括号里的，到不再用为止包起来。
pub(super) fn braces(list: Vec<Stmt>) -> Vec<Stmt> {
    let mut list: Vec<Stmt> = list.into_iter().map(inner_braces).collect();
    for _ in 0..list.len() {
        let mut own: BTreeMap<usize, usize> = BTreeMap::new();
        let mut found = None;
        for (j, s) in list.iter().enumerate() {
            let direct = match s {
                Stmt::Var(l) => l.iter().filter_map(|v| slot_of(&v.0)).collect(),
                Stmt::Function(f) => f.name.as_deref().and_then(slot_of).into_iter().collect(),
                s => first_slot(s).into_iter().collect::<Vec<_>>(),
            };
            if !matches!(s, Stmt::Var(_) | Stmt::Function(_)) {
                let mut fresh = BTreeSet::new();
                declared_slots(s, &mut fresh);
                if let Some((x, i)) = fresh.iter().find_map(|x| own.get(x).map(|i| (*x, *i))) {
                    found = Some((x, i, j));
                    break;
                }
            }
            for x in direct {
                own.entry(x).or_insert(j);
            }
        }
        let Some((x, i, j)) = found else { break };
        let Some(k) = (i..j).find(|k| freed(x, list.get(k + 1..).unwrap_or_default().iter())) else { break };
        let block: Vec<Stmt> = list.splice(i..=k, [Stmt::Empty]).collect();
        if let Some(s) = list.get_mut(i) {
            *s = Stmt::Block(braces(block));
        }
    }
    list
}

pub(super) fn inner_braces(s: Stmt) -> Stmt {
    let one = |s: Box<Stmt>| Box::new(inner_braces(*s));
    match s {
        Stmt::Block(b) => Stmt::Block(braces(b)),
        Stmt::If(c, a, b) => Stmt::If(c, one(a), b.map(one)),
        Stmt::While(c, b) => Stmt::While(c, one(b)),
        Stmt::DoWhile(b, c) => Stmt::DoWhile(one(b), c),
        Stmt::For(a, c, p, b) => Stmt::For(a, c, p, one(b)),
        Stmt::With(c, b) => Stmt::With(c, one(b)),
        Stmt::Try(a, n, b) => Stmt::Try(one(a), n, one(b)),
        s => s,
    }
}

/// 最后一条在改条件里的变量的 while → for。
pub(super) fn counted(c: Expr, b: Stmt) -> Stmt {
    if let Stmt::Block(l) = &b
        && let Some((Stmt::Expr(step), body)) = l.split_last()
        && !matches!(step, Expr::Assign(None, ..))
        && counts(step, Some(&c))
        && !body.iter().any(continues)
    {
        return Stmt::For(None, Some(c), Some(step.clone()), Box::new(Stmt::Block(body.to_vec())));
    }
    Stmt::While(c, Box::new(b))
}
