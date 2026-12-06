//! 语句。

use super::*;

impl Flow<'_> {
    pub(super) fn block(&self, cx: &Cx, mut i: usize, end: usize) -> Result<Vec<(usize, Stmt)>> {
        let mut out = Vec::new();
        while i < end {
            let (list, next, low) = self.stmt(cx, i, end)?;
            ensure!(next > i && next <= end, "{}", tr!("语句没有前进", "statement makes no progress"));
            self.push(cx, &mut out, i, list, low)?;
            i = next;
        }
        Ok(out.into_iter().map(|x| (x.0, x.1)).collect())
    }

    /// 加一条语句；临时寄存器接着上一条往后用的，是逗号连起来的。
    pub(super) fn push(&self, cx: &Cx, out: &mut Vec<(usize, Stmt, Option<i32>)>, i: usize, list: Vec<Stmt>, low: Option<i32>) -> Result<()> {
        let mut list = list.into_iter();
        if low.is_some_and(|l| l > cx.base)
            && matches!(out.last(), Some((_, Stmt::Expr(_), _)))
            && let Some(mut first) = list.next()
        {
            let mut at = i;
            while let Some((_, Stmt::Expr(p), l)) = out.last() {
                first = match first {
                    Stmt::Expr(e) => Stmt::Expr(comma(p, &e)),
                    Stmt::If(c, a, b) => Stmt::If(comma(p, &c), a, b),
                    Stmt::Return(Some(e)) => Stmt::Return(Some(comma(p, &e))),
                    Stmt::Throw(e) => Stmt::Throw(comma(p, &e)),
                    s => {
                        first = s;
                        break;
                    }
                };
                let enough = *l == Some(cx.base);
                at = out.pop().map_or(at, |x| x.0);
                if enough {
                    break;
                }
            }
            out.push((at, first, Some(cx.base)));
            out.extend(list.map(|s| (i, s, low)));
            return Ok(());
        }
        // 语句的临时寄存器都是从头用起的。
        ensure!(low.is_none_or(|l| l == cx.base), "{}", trf!("#{i} 的临时寄存器不是从头用起", "temporaries of #{i} do not start at the base"));
        out.extend(list.map(|s| (i, s, low)));
        Ok(())
    }

    pub(super) fn body(&self, cx: &Cx, i: usize, end: usize) -> Result<Stmt> {
        Ok(Stmt::Block(self.loops(self.block(cx, i, end)?.into_iter().map(|x| x.1).collect())))
    }

    /// 原来的目标：直接就是，或者在 `from..=to` 里某个跳转上、接着跳到那里。
    pub(super) fn origins(&self, cx: &Cx, op: &str, t: usize, from: usize, to: usize) -> Vec<usize> {
        let mut out = Vec::new();
        if t >= from && t <= to {
            out.push(t);
        }
        // 从后往前：前面的要是的话后面就有走不到的语句。
        out.extend((from..=to).rev().filter(|&q| {
            q != t
                && self.is(q, "jmp")
                && thread(self.ins, op, q) == t
                // 那个跳转自己得是条语句，或者是这一段的末尾。
                && (q == to || self.jump_at(q).is_some_and(|x| self.leave(cx, x, 0).is_ok()))
        }));
        out
    }

    pub(super) fn stmt(&self, cx: &Cx, i: usize, end: usize) -> Result<(Vec<Stmt>, usize, Option<i32>)> {
        self.burn()?;
        // 循环。
        let back = self.back_from.get(&i).and_then(|list| list.iter().rev().copied().find(|&j| j < end));
        if let Some(j) = back
            && !cx.opened.iter().any(|o| o.0 == i && o.1 <= j)
        {
            let r = if self.is(j, "jmp") { self.looping(cx, i, j) } else { self.do_while(cx, i, j) };
            if let Ok(s) = r {
                return Ok((vec![s], j + 1, None));
            }
        }
        let x = self.at(i)?;
        match x.op {
            "jmp" => {
                let t = target(x).context(tr!("跳转没有目标", "jump without a target"))?;
                let s = self.leave(cx, t, 0).with_context(|| trf!("#{i} 的跳转不知道是什么", "unknown jump at #{i}"))?;
                return Ok((vec![s], i + 1, None));
            }
            "extry" => {
                let mut n = i;
                while self.is(n, "extry") {
                    n += 1;
                }
                let t = self.jump_at(n).context(tr!("extry 后面不是跳转", "no jump after extry"))?;
                let s = self.leave(cx, t, n - i).with_context(|| trf!("#{n} 的跳转不知道是什么", "unknown jump at #{n}"))?;
                return Ok((vec![s], n + 1, None));
            }
            "debugger" => return Ok((vec![Stmt::Debugger], i + 1, None)),
            "entry" => return self.trying(cx, i, end).map(|(s, n)| (s, n, None)),
            _ => {}
        }
        if let Ok(Some((s, n))) = self.scoped(cx, i, end) {
            return Ok((s, n, None));
        }
        let first = self.simple(cx, i, end);
        // 一条语句编回去对不上：`!` 换一种写法。
        let ok = |r: &Result<(Vec<Stmt>, usize, Option<i32>)>| match r {
            Ok((l, n, _)) => match l.as_slice() {
                [s @ (Stmt::Expr(_) | Stmt::Return(_) | Stmt::Throw(_))] => self.agrees(cx, Piece::Stmt(s), i, n - 1),
                _ => true,
            },
            Err(_) => false,
        };
        if !ok(&first) {
            let old = self.demorgan.get();
            for mode in modes(old).into_iter().skip(1) {
                self.demorgan.set(mode);
                let second = self.simple(cx, i, end);
                self.demorgan.set(old);
                if ok(&second) {
                    return second;
                }
            }
        }
        first
    }

    pub(super) fn simple(&self, cx: &Cx, i: usize, end: usize) -> Result<(Vec<Stmt>, usize, Option<i32>)> {
        let mut st = St::from(i);
        let mut out = Vec::new();
        match self.run(cx, &mut st, i, end, &mut out)? {
            End::Done(n) => Ok((out.into_iter().map(statement).collect(), n, self.low(i, n - 1))),
            End::Stop => Ok((out.into_iter().map(statement).collect(), end, self.low(i, end - 1))),
            End::Return(e, mut n) => {
                for _ in 0..cx.tries {
                    ensure!(self.is(n, "extry"), "{}", tr!("return 前面没有 extry", "no extry before return"));
                    n += 1;
                }
                ensure!(self.is(n, "ret"), "{}", tr!("srv 后面不是 ret", "no ret after srv"));
                let mut list: Vec<Stmt> = out.into_iter().map(statement).collect();
                list.push(Stmt::Return(if e == Expr::Void { None } else { Some(e) }));
                Ok((list, n + 1, self.low(i, n)))
            }
            End::Throw(e, n) => {
                let mut list: Vec<Stmt> = out.into_iter().map(statement).collect();
                list.push(Stmt::Throw(e));
                Ok((list, n, self.low(i, n - 1)))
            }
            End::Cond(k) => {
                let (s, n) = self.conditional(cx, &st, k, end, out.is_empty().then_some(i))?;
                let mut list: Vec<Stmt> = out.into_iter().map(statement).collect();
                list.push(s);
                Ok((list, n, self.low(i, k)))
            }
        }
    }

    /// 反编译 `break` / `continue` 语句。
    pub(super) fn leave(&self, cx: &Cx, t: usize, extry: usize) -> Result<Stmt> {
        let same = |at: usize| t == at || thread(self.ins, "jmp", at) == t;
        if let Some(l) = cx.loops.last() {
            let (exit, tries) = match l {
                Loop::Loop(b, _, n) => (*b, *n),
                Loop::Switch(b, n) => (*b, *n),
            };
            if cx.tries - tries == extry && same(exit) {
                return Ok(Stmt::Break);
            }
        }
        if let Some(Loop::Loop(_, c, n)) = cx.loops.iter().rev().find(|l| matches!(l, Loop::Loop(..)))
            && cx.tries - n == extry
            && same(*c)
        {
            return Ok(Stmt::Continue);
        }
        bail!("{}", tr!("不是 break、continue", "neither break nor continue"))
    }

    /// 反编译 `if` 条件语句。
    pub(super) fn conditional(&self, cx: &Cx, st: &St, k: usize, end: usize, begin: Option<usize>) -> Result<(Stmt, usize)> {
        let (nodes, _) = self.gather(cx, st, k, end)?;
        let mut last = None;
        for (cond, b, e) in self.conditions(cx, &nodes, begin) {
            let op = self.ins.get(b - 1).map_or("jnf", |x| x.op);
            for t in self.origins(cx, op, e, b, end) {
                match self.arms(cx, &cond, b, t, end) {
                    Ok(r) => return Ok(r),
                    Err(e) => last = Some(e),
                }
            }
        }
        Err(last.unwrap_or_else(|| anyhow::anyhow!("{}", trf!("#{k} 的条件不知道是什么", "unknown condition at #{k}"))))
    }

    pub(super) fn arms(&self, cx: &Cx, cond: &Expr, b: usize, t: usize, end: usize) -> Result<(Stmt, usize)> {
        // 里面的临时寄存器接着条件的往后用：是 `式子 if 条件`。
        if t > b
            && let Some(low) = self.low(b, t - 1)
            && low > cx.base
        {
            let inner = Cx { base: low, ..cx.clone() };
            if let Ok(l) = self.block(&inner, b, t)
                && let [(_, Stmt::Expr(e))] = l.as_slice()
            {
                return Ok((Stmt::Expr(Expr::If(Box::new(e.clone()), Box::new(cond.clone()))), t));
            }
        }
        let alone = || -> Result<(Stmt, usize)> { Ok((Stmt::If(cond.clone(), Box::new(self.body(cx, b, t)?), None), t)) };
        // 前面是跳转：可能有 else。
        if t > b
            && let Some(x) = self.jump_at(t - 1)
        {
            // 正好跳到下一条的，先当 switch 末尾的跳转。
            if x == t
                && let Ok(r) = alone()
            {
                return Ok(r);
            }
            let direct = x >= t && x <= end;
            let mut places = self.origins(cx, "jmp", x, t, end);
            if !direct {
                // 是 break 的话不当 else。
                let stays = self.leave(cx, x, 0);
                if matches!(stays, Ok(Stmt::Break)) || (stays.is_ok() && !places.contains(&end)) {
                    places.clear();
                } else {
                    places.sort_by_key(|p| *p != end);
                }
            }
            if !places.is_empty()
                && let Ok(a) = self.body(cx, b, t - 1)
            {
                for p in places {
                    if let Ok(c) = self.body(cx, t, p) {
                        return Ok((Stmt::If(cond.clone(), Box::new(a), Some(Box::new(chain(c)))), p));
                    }
                }
            }
        }
        alone()
    }

    /// while、for：末尾 `j` 跳回 `i`。
    pub(super) fn looping(&self, cx: &Cx, i: usize, j: usize) -> Result<Stmt> {
        let mut inner = cx.clone();
        inner.opened.push((i, j));
        // 条件。
        let mut st = St::from(i);
        let mut out = Vec::new();
        let mut heads: Vec<(Option<Expr>, usize)> = Vec::new();
        if let Ok(End::Cond(k)) = self.run(&inner, &mut st, i, j, &mut out)
            && out.is_empty()
            && let Ok((nodes, _)) = self.gather(&inner, &st, k, j)
        {
            for (cond, b, e) in self.conditions(&inner, &nodes, Some(i)) {
                let op = self.ins.get(b - 1).map_or("jnf", |x| x.op);
                if e == j + 1 || thread(self.ins, op, j + 1) == e {
                    heads.push((Some(cond), b));
                }
            }
        }
        heads.push((None, i));
        // 条件里有 `--i`、逗号。
        if heads.len() == 1 {
            let mut st = St::from(i);
            let mut at = i;
            while at < j {
                let Ok(Some(n)) = self.advance(&inner, &mut st, at, j, true) else { break };
                at = n;
            }
            if matches!(self.ins.get(at).map(|x| x.op), Some("jf" | "jnf"))
                && let Ok((nodes, _)) = self.gather(&inner, &st, at, j)
            {
                for (cond, b, e) in self.conditions(&inner, &nodes, Some(i)) {
                    let op = self.ins.get(b - 1).map_or("jnf", |x| x.op);
                    if e == j + 1 || thread(self.ins, op, j + 1) == e {
                        heads.push((Some(cond), b));
                    }
                }
            }
        }
        let mut last = None;
        // continue 跳到后置的式子：像计数的先当 for，别的先当 while。
        for counting in [true, false] {
            for (cond, b) in &heads {
                for c in self.posts(*b, j) {
                    let mut f = inner.clone();
                    f.loops.push(Loop::Loop(j + 1, c, cx.tries));
                    let Some(post) = self.post(&f, c, j) else { continue };
                    if counts(&post, cond.as_ref()) == counting
                        && let Ok(body) = self.body(&f, *b, c)
                    {
                        return Ok(Stmt::For(None, cond.clone(), Some(post), Box::new(body)));
                    }
                }
                if !counting {
                    continue;
                }
                let mut f = inner.clone();
                f.loops.push(Loop::Loop(j + 1, if cond.is_some() { i } else { j }, cx.tries));
                match self.body(&f, *b, j) {
                    Ok(body) => {
                        return Ok(match cond {
                            Some(c) => Stmt::While(c.clone(), Box::new(body)),
                            None => Stmt::For(None, None, None, Box::new(body)),
                        });
                    }
                    Err(e) => last = Some(e),
                }
            }
        }
        Err(last.unwrap_or_else(|| anyhow::anyhow!("{}", tr!("循环不知道是什么", "unknown loop"))))
    }

    /// continue 可能跳到的后置式子的开头，从后往前。
    pub(super) fn posts(&self, b: usize, j: usize) -> Vec<usize> {
        let mut out: BTreeSet<usize> = BTreeSet::new();
        for k in b..j {
            if let Some(t) = self.jump_at(k)
                && t > k + 1
                && t < j
            {
                out.insert(t);
            }
        }
        // 到末尾没有跳转。
        out.into_iter()
            .rev()
            .filter(|&c| (c..j).all(|k| self.ins.get(k).is_some_and(|x| !matches!(x.op, "jmp" | "srv" | "ret" | "throw" | "entry" | "extry"))))
            .collect()
    }

    pub(super) fn post(&self, cx: &Cx, c: usize, j: usize) -> Option<Expr> {
        let list = self.block(cx, c, j).ok()?;
        let mut out: Option<Expr> = None;
        for (_, s) in list {
            let Stmt::Expr(e) = s else { return None };
            out = Some(match out {
                Some(a) => Expr::Comma(Box::new(a), Box::new(e)),
                None => e,
            });
        }
        out
    }

    pub(super) fn do_while(&self, cx: &Cx, i: usize, j: usize) -> Result<Stmt> {
        let mut inner = cx.clone();
        inner.opened.push((i, j));
        for c in (i..=j).rev() {
            if self.busy(cx, c) {
                continue;
            }
            let mut st = St::from(c);
            let mut out = Vec::new();
            let Ok(End::Cond(k)) = self.run(&inner, &mut st, c, j + 1, &mut out) else { continue };
            if !out.is_empty() {
                continue;
            }
            let Ok((nodes, _)) = self.gather(&inner, &st, k, j + 1) else { continue };
            let Some(n) = nodes.iter().position(|n| n.1 == j) else { continue };
            let list: Vec<Node> = nodes.get(..=n).unwrap_or_default().iter().map(|n| n.0.clone()).collect();
            let old = self.demorgan.get();
            let mut conds = Vec::new();
            for mode in modes(old) {
                self.demorgan.set(mode);
                let Some(n) = self.reduce(list.clone()) else { break };
                match (n.yes, n.no) {
                    (Dest::At(y), Dest::At(e)) if y == i && e == j + 1 => conds.push(n.cond),
                    (Dest::At(e), Dest::At(y)) if y == i && e == j + 1 => conds.push(self.negate(n.cond)),
                    _ => {}
                }
            }
            self.demorgan.set(old);
            let Some(cond) = conds.iter().find(|e| self.agrees(&inner, Piece::Back(e), c, j)).or(conds.first()).cloned() else { continue };
            let mut f = inner.clone();
            f.loops.push(Loop::Loop(j + 1, c, cx.tries));
            if let Ok(body) = self.body(&f, i, c) {
                return Ok(Stmt::DoWhile(Box::new(body), cond));
            }
        }
        bail!("{}", tr!("do while 的条件不知道是什么", "unknown do-while condition"))
    }

    pub(super) fn trying(&self, cx: &Cx, i: usize, end: usize) -> Result<(Vec<Stmt>, usize)> {
        let x = self.at(i)?;
        let h = target(x).context(tr!("entry 没有目标", "entry without a target"))?;
        ensure!(x.args.get(1) == Some(&Operand::Reg(cx.base)), "{}", tr!("entry 的寄存器不对", "bad entry register"));
        let mut inner = cx.clone();
        inner.tries += 1;
        let mut last = None;
        for start in self.origins(cx, "entry", h, i + 3, end) {
            if !self.is(start - 2, "extry") {
                continue;
            }
            let Some(x) = self.jump_at(start - 1) else { continue };
            let body = match self.body(&inner, i + 1, start - 2) {
                Ok(b) => b,
                Err(e) => {
                    last = Some(e);
                    continue;
                }
            };
            for stop in self.origins(cx, "jmp", x, start, end) {
                let (mut at, mut name) = (start, None);
                if let Some(c) = self.ins.get(start)
                    && c.op == "cp"
                    && let [Operand::Reg(r), Operand::Reg(s)] = c.args.as_slice()
                    && *r < -2
                    && *s == cx.base
                {
                    name = Some(slot_name((-3 - r) as usize));
                    at += 1;
                }
                if at > stop {
                    continue;
                }
                match self.body(cx, at, stop) {
                    Ok(b) => return Ok((vec![Stmt::Try(Box::new(body), name, Box::new(b))], stop)),
                    Err(e) => last = Some(e),
                }
            }
        }
        Err(last.unwrap_or_else(|| anyhow::anyhow!("{}", trf!("#{i} 的 try 不知道到哪", "unknown try at #{i}"))))
    }

    /// `with`、`switch`：第一个值放在最低的临时寄存器里，一直用着。
    pub(super) fn scoped(&self, cx: &Cx, i: usize, end: usize) -> Result<Option<(Vec<Stmt>, usize)>> {
        let f = cx.base;
        let mut st = St::from(i);
        let mut at = i;
        // 走到只剩它一个值。
        let (with, value) = loop {
            if at >= end {
                return Ok(None);
            }
            let x = self.at(at)?;
            if matches!(x.op, "jmp" | "srv" | "ret" | "throw" | "entry" | "extry" | "debugger") {
                return Ok(None);
            }
            let before = st.float.len();
            match self.advance(cx, &mut st, at, end, true) {
                Ok(Some(n)) => at = n,
                _ => return Ok(None),
            }
            let only = st.flag.is_none() && st.float.len() == before && before == 0 && st.regs.len() == 1;
            if only
                && let Some(v) = st.regs.get(&f)
                && let Some(kind) = self.lasting(f, at, end)
            {
                break (kind, v.clone());
            }
            if st.regs.is_empty() && st.flag.is_none() && before == 0 && st.float.len() == 1 {
                // 算了没人用。
                if at > 0
                    && self.fx.get(at - 1).is_some_and(|e| e.def == Some(f))
                    && let Some(kind) = self.lasting(f, at, end)
                    && let Some(v) = st.float.pop()
                {
                    break (kind, v);
                }
                return Ok(None);
            }
            if !self.busy(cx, at) {
                return Ok(None);
            }
        };
        let mut inner = cx.clone();
        inner.base += 1;
        if with {
            inner.withs.push(f);
            return self.within(cx, &inner, value, at, end).map(Some);
        }
        self.switching(&inner, value, at, end).map(Some)
    }

    /// 寄存器 `f` 从 `at` 起是不是一直用着：`with` 是 true、`switch` 是 false。
    pub(super) fn lasting(&self, f: i32, at: usize, end: usize) -> Option<bool> {
        let mut bases: Vec<usize> = Vec::new();
        let mut tests: Vec<usize> = Vec::new();
        let mut early = false;
        let mut over = end;
        for k in at..end {
            let x = self.ins.get(k)?;
            let e = self.fx.get(k)?;
            if e.uses_contains(f) {
                let name_key = matches!(x.args.get(1), Some(Operand::Const(_))) || matches!(x.args.get(2), Some(Operand::Const(_)));
                let object = match x.op {
                    "spd" | "spde" | "spds" => x.args.first(),
                    "gpd" | "gpds" | "calld" | "incpd" | "decpd" | "typeofd" | "deld" => x.args.get(1),
                    op if ARITH.iter().any(|a| a.2 == op) => x.args.get(1),
                    _ => None,
                };
                let alone = e.uses_count(f) == 1;
                if name_key && alone && object == Some(&Operand::Reg(f)) {
                    // 取出来又加：后置，算一次。
                    let post = matches!(x.op, "incpd" | "decpd")
                        && bases.last() == Some(&(k.wrapping_sub(1)))
                        && self.ins.get(k.wrapping_sub(1)).is_some_and(|p| p.op == "gpd" && p.args.get(1..) == x.args.get(1..));
                    if !post {
                        bases.push(k);
                    }
                    // 正常的写法是对象最后算，算完马上用。
                    early |= bases.first().is_some_and(|b| *b > at);
                    // 取出来的当函数调用：正常的写法是 calld。
                    if x.op == "gpd"
                        && let Some(g @ Operand::Reg(r)) = x.args.first()
                        && let Some(y) = (k + 1..end).find(|&m| self.fx.get(m).is_some_and(|me| me.uses_contains(*r))).and_then(|m| self.ins.get(m))
                    {
                        early |= y.op == "call" && y.args.get(1) == Some(g);
                    }
                } else if x.op == "ceq" && x.args.first() == Some(&Operand::Reg(f)) && alone && self.is(k + 1, "jnf") {
                    tests.push(k);
                } else {
                    return None;
                }
            }
            if e.def == Some(f) {
                over = k;
                break;
            }
        }
        // 从变量拷贝来的、又没有改：只有 with、switch 这样写。
        let copied = at > 0
            && self.ins.get(at - 1).is_some_and(|x| {
                x.op == "cp" && x.args.first() == Some(&Operand::Reg(f)) && matches!(x.args.get(1), Some(Operand::Reg(r)) if *r <= 0 || *r > f)
            });
        // 一条语句完了，后面的临时寄存器从 f+1 用起：还在 with 里。
        if let Some(k) = bases.last()
            && self.is(*k, "gpd")
            && let Some(p) = (k + 1..over).find(|p| {
                let clear = |p: usize| self.live.get(p).is_some_and(|l| !l.iter().any(|r| r == 0 || r as i32 > f));
                // 前面没有跳到后面还要用值的地方的。
                clear(*p) && !(at..*p).any(|q| self.ins.get(q).and_then(target).is_some_and(|t| t > *p && !clear(t)))
            })
        {
            let next = (p..end)
                .filter_map(|q| Some((q, self.low(p, q)?)))
                .find(|(q, _)| self.live.get(q + 1).is_some_and(|l| !l.iter().any(|r| r == 0 || r as i32 >= f)));
            early |= next.is_some_and(|n| n.1 == f + 1);
        }
        match (bases.len(), tests.len()) {
            (0, 0) if copied => Some(!self.is(at, "jmp")),
            (0, 0) => {
                // 没人用的值：后面的临时寄存器不从头用起的是 with。
                let next = self.fx.get(at..end)?.iter().filter_map(|e| e.def).find(|&r| r > 0);
                (next.is_some_and(|r| r > f) && !self.live.get(at)?.has(f as usize)).then_some(true)
            }
            (_, 0) if copied => Some(true),
            (0, _) if copied => Some(false),
            (0, 1) => {
                // 一个 case：末尾有个跳到下一条的跳转。
                let j = tests.first()? + 1;
                let t = self.ins.get(j).and_then(target)?;
                (t > j + 1 && self.jump_at(t - 1) == Some(t)).then_some(false)
            }
            (0, _) => Some(false),
            (n, 0) if n >= 2 || early => Some(true),
            _ => None,
        }
    }

    pub(super) fn within(&self, cx: &Cx, inner: &Cx, value: Expr, at: usize, end: usize) -> Result<(Vec<Stmt>, usize)> {
        let f = cx.base;
        // 最后一次用到。
        let mut last = None;
        for k in at..end {
            let Some(e) = self.fx.get(k) else { break };
            if e.uses_contains(f) {
                last = Some(k);
            }
            if e.def == Some(f) {
                break;
            }
        }
        // 里面的语句，和后面还不知道在不在里面的。
        let (mut list, mut pending, mut over) = (Vec::new(), Vec::new(), at);
        let mut i = at;
        while i < end {
            let done = last.is_none_or(|l| i > l);
            let (s, n, low) = match self.stmt(inner, i, end) {
                Ok(r) => r,
                Err(_) if done => break,
                Err(e) => return Err(e),
            };
            // 后面的语句的临时寄存器还从里面的号起，或者用到里面声明的变量：还在里面。
            let lowest = low.or_else(|| self.low(i, n - 1));
            let inside = !done
                || match lowest {
                    Some(l) if l <= f => break,
                    Some(_) => true,
                    None => self.needs(at, i, n),
                };
            pending.push((i, s, low));
            if inside {
                for (i, s, low) in pending.drain(..) {
                    self.push(inner, &mut list, i, s, low)?;
                }
                over = n;
            }
            i = n;
        }
        ensure!(last.is_none_or(|l| over > l), "{}", tr!("with 到不了末尾", "with does not reach its end"));
        Ok((vec![Stmt::With(value, Box::new(Stmt::Block(self.loops(list.into_iter().map(|x| x.1).collect()))))], over))
    }

    /// `i..n` 用到的变量是不是在 `at..i` 里才有的。
    pub(super) fn needs(&self, at: usize, i: usize, n: usize) -> bool {
        let used: BTreeSet<i32> = self.fx.get(i..n).unwrap_or_default().iter().flat_map(Effect::uses).filter(|&r| r < -2).collect();
        let written =
            |a: usize, b: usize| -> BTreeSet<i32> { self.fx.get(a..b).unwrap_or_default().iter().filter_map(|e| e.def).filter(|&r| r < -2).collect() };
        let (before, inside) = (written(0, at), written(at, i));
        used.iter().any(|r| inside.contains(r) && !before.contains(r) && (-3 - r) as usize >= self.args)
    }

    /// 比较的开头：从 `p` 起算出值，`ceq f`、`jnf`。返回值和跳转的位置。
    pub(super) fn test(&self, cx: &Cx, f: i32, p: usize, end: usize) -> Option<(Expr, usize)> {
        let mut st = St::from(p);
        let mut at = p;
        while at < end {
            let x = self.ins.get(at)?;
            if x.op == "ceq" && x.args.first() == Some(&Operand::Reg(f)) && self.is(at + 1, "jnf") {
                let Some(Operand::Reg(r)) = x.args.get(1) else { return None };
                let e = self.read(cx, &st, *r).ok()?;
                let e = self.lead(&mut st, e);
                return Some((e, at + 1));
            }
            if matches!(x.op, "jmp" | "srv" | "ret" | "throw" | "entry" | "extry" | "debugger") || self.fx.get(at).is_some_and(|e| e.def == Some(f)) {
                return None;
            }
            at = self.advance(cx, &mut st, at, end, true).ok()??;
        }
        None
    }

    pub(super) fn switching(&self, cx: &Cx, value: Expr, at: usize, end: usize) -> Result<(Vec<Stmt>, usize)> {
        let f = cx.base - 1;
        // 最后一次比较。
        let mut far = at;
        for k in at..end {
            let Some(x) = self.ins.get(k) else { break };
            if x.op == "ceq" && x.args.first() == Some(&Operand::Reg(f)) {
                far = k;
            }
            if self.fx.get(k).is_some_and(|e| e.def == Some(f)) {
                break;
            }
        }
        let mut last = None;
        for stop in (far + 1..=end).rev() {
            // 末尾：`jmp 结尾`，或者 `jmp 结尾`、`jmp default`。
            let to_end = |k: usize| self.jump_at(k).is_some_and(|t| t == stop || thread(self.ins, "jmp", stop) == t);
            let plain = stop > at && to_end(stop - 1) && stop - 1 > far;
            let default = stop > at + 1 && to_end(stop - 2) && self.jump_at(stop - 1).is_some() && stop - 2 > far;
            for (ok, tail) in [(plain, stop.wrapping_sub(1)), (default, stop.wrapping_sub(2))] {
                if !ok {
                    continue;
                }
                let mut inner = cx.clone();
                inner.loops.push(Loop::Switch(stop, cx.tries));
                match self.cases(&inner, f, at, tail, stop, None) {
                    Ok(list) => return Ok((vec![Stmt::Switch(value, list)], stop)),
                    Err(e) => last = Some(e),
                }
            }
        }
        Err(last.unwrap_or_else(|| anyhow::anyhow!("{}", trf!("#{at} 的 switch 不知道到哪", "unknown switch at #{at}"))))
    }

    /// 各个 case；`tail`：最后一个 case 末尾的跳转。
    pub(super) fn cases(&self, cx: &Cx, f: i32, p: usize, tail: usize, stop: usize, default: Option<usize>) -> Result<Vec<Stmt>> {
        self.burn()?;
        let dispatch = (tail + 2 == stop).then(|| self.jump_at(stop - 1)).flatten();
        // case 的开头。
        let (label, b) = if let Some((e, j)) = self.test(cx, f, p, tail) {
            (Some(e), j + 1)
        } else {
            ensure!(self.is(p, "jmp"), "{}", tr!("无法识别的 case 开头", "unknown case"));
            (None, p + 1)
        };
        let miss = self.ins.get(b - 1).and_then(target).context(tr!("case 没有跳转", "case without a jump"))?;
        let op = self.ins.get(b - 1).map_or("jnf", |x| x.op);
        // 写了几个 default 的，最后一个才算。
        let default = if label.is_none() { Some(b) } else { default };
        // 内容到哪：后面是跳转（落到下一个 case 的内容）、再后面是下一个 case 的开头。
        let mut last = None;
        for q in b..=tail {
            if !self.is(q, "jmp") || (q + 1 != miss && thread(self.ins, op, q + 1) != miss) {
                continue;
            }
            if q != tail {
                // 下一个 case 的内容的开头。
                let head = match self.test(cx, f, q + 1, tail) {
                    Some((_, j)) => Some(j + 1),
                    None if self.is(q + 1, "jmp") && dispatch.is_some() => Some(q + 2),
                    None => None,
                };
                let Some(h) = head else { continue };
                let Some(t) = self.jump_at(q) else { continue };
                if t != h && thread(self.ins, "jmp", h) != t {
                    continue;
                }
            } else {
                let right = match (default, dispatch) {
                    (Some(b), Some(d)) => d == b || thread(self.ins, "jmp", b) == d,
                    (None, None) => true,
                    _ => false,
                };
                if !right {
                    continue;
                }
            }
            let list = match self.block(cx, b, q) {
                Ok(l) => l,
                Err(e) => {
                    last = Some(e);
                    continue;
                }
            };
            let rest = if q == tail { Ok(Vec::new()) } else { self.cases(cx, f, q + 1, tail, stop, default) };
            match rest {
                Ok(rest) => {
                    let mut out = vec![Stmt::Case(label)];
                    out.extend(self.loops(list.into_iter().map(|x| x.1).collect()));
                    out.extend(rest);
                    return Ok(out);
                }
                Err(e) => last = Some(e),
            }
        }
        Err(last.unwrap_or_else(|| anyhow::anyhow!("{}", tr!("case 的内容不知道到哪", "unknown end of case"))))
    }

    /// `init; while(cond) { …; step; }` → for（里面没有 continue）。
    pub(super) fn loops(&self, list: Vec<Stmt>) -> Vec<Stmt> {
        if !self.pull {
            return list;
        }
        let mut out: Vec<Stmt> = Vec::new();
        let mut rest = list.into_iter().collect::<std::collections::VecDeque<_>>();
        while let Some(s) = rest.pop_front() {
            let s = match s {
                Stmt::While(c, b) => counted(c, *b),
                s => s,
            };
            let Stmt::For(None, c, Some(p), b) = s else {
                out.push(s);
                continue;
            };
            // 前面给循环变量赋初值的几条。
            let mut from = None;
            for (n, s) in out.iter().enumerate().rev() {
                let Some(slot) = first_slot(s) else { break };
                let name = slot_name(slot);
                if has(&p, &name) && c.as_ref().is_none_or(|c| has(c, &name)) {
                    from = Some((n, slot));
                }
            }
            let run: Vec<usize> = from.map(|(n, _)| out.get(n..).unwrap_or_default().iter().filter_map(first_slot).collect()).unwrap_or_default();
            let ascending = run.windows(2).all(|w| matches!(w, [a, b] if *b == a + 1));
            let init = match from {
                Some((n, slot)) if ascending && freed(slot, rest.iter()) => {
                    let mut e: Option<Expr> = None;
                    for s in out.split_off(n) {
                        let Stmt::Expr(x) = s else { continue };
                        e = Some(match e {
                            Some(a) => Expr::Comma(Box::new(a), Box::new(x)),
                            None => x,
                        });
                    }
                    e.map(|e| Box::new(Stmt::Expr(e)))
                }
                _ => None,
            };
            out.push(Stmt::For(init, c, Some(p), b));
        }
        out
    }
}

/// 一条效果 → 语句。`cl 变量` 是声明；函数放进变量是函数声明。
pub(super) fn statement(e: Expr) -> Stmt {
    if let Expr::Assign(None, l, r) = &e
        && let Expr::Symbol(n) = l.as_ref()
        && slot_of(n).is_some()
    {
        match r.as_ref() {
            Expr::Super => return Stmt::Var(vec![(n.clone(), None)]),
            Expr::Func(f) if f.name.is_some() => {
                // 变量的名字在起名时换成函数名。
                return Stmt::Function(Function { name: Some(n.clone()), ..(**f).clone() });
            }
            _ => {}
        }
    }
    Stmt::Expr(e)
}

/// else 里只有一个 if 的写成 else if。
pub(super) fn chain(s: Stmt) -> Stmt {
    match s {
        Stmt::Block(mut b) if b.len() == 1 && matches!(b.first(), Some(Stmt::If(..))) => b.pop().unwrap_or(Stmt::Empty),
        s => s,
    }
}

/// 这一层循环里有 continue。
pub(super) fn continues(s: &Stmt) -> bool {
    match s {
        Stmt::Continue => true,
        Stmt::Block(b) | Stmt::Switch(_, b) => b.iter().any(continues),
        Stmt::If(_, a, b) => continues(a) || b.as_ref().is_some_and(|b| continues(b)),
        Stmt::With(_, b) => continues(b),
        Stmt::Try(a, _, b) => continues(a) || continues(b),
        _ => false,
    }
}
