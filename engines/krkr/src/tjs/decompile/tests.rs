//! 源码 → 指令 → 源码。

use super::*;
use crate::tjs::parser;
use crate::tjs::print::script;

/// 把源码编成各对象（照编译器的先后编号）。
struct Build {
    bodies: Vec<Body>,
}

impl Build {
    fn body(&mut self, name: &str, kind: i32, parent: i32) -> usize {
        self.bodies.push(Body {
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

    fn function(&mut self, f: &mut Function, parent: usize, base: Option<&Expr>) {
        let k = self.body(f.name.as_deref().unwrap_or_default(), if f.name.is_some() { 1 } else { 2 }, parent as i32);
        f.object = Some(k);
        for d in f.params.iter_mut().filter_map(|p| p.default.as_mut()) {
            self.expr(d, k);
        }
        self.list(&mut f.body, k);
        let kind = if f.name.is_some() { Kind::Function } else { Kind::Expr };
        let name = f.name.clone().unwrap_or_default();
        let s = Source { kind, name: &name, params: &f.params, rest: f.rest.as_ref(), body: &f.body, extends: &[], base };
        let ins = compile::compile(&s).unwrap();
        let b = &mut self.bodies[k];
        b.ins = ins;
        b.args = f.params.len();
        match f.rest {
            Some(Collapse::Named(_)) => b.collapse = f.params.len() as i32,
            Some(Collapse::Unnamed) => b.unnamed = 1,
            None => {}
        }
        self.own(k, parent);
    }

    /// 函数、类里的登记在自己身上。
    fn own(&mut self, k: usize, parent: usize) {
        if matches!(self.bodies[parent].kind, 1 | 6) && matches!(self.bodies[k].kind, 1 | 3 | 6) {
            let name = self.bodies[k].name.clone();
            self.bodies[k].properties = vec![(name, k)];
        }
    }

    fn property(&mut self, p: &mut Property, parent: usize, base: Option<&Expr>) {
        let k = self.body(&p.name, 3, parent as i32);
        p.object = Some(k);
        let one = |s: &mut Self, kind: Kind, n: i32, params: &[Param], body: &mut Vec<Stmt>| {
            let g = s.body("", n, k as i32);
            s.list(body, g);
            s.bodies[g].ins = compile::compile(&Source { kind, name: "", params, rest: None, body, extends: &[], base }).unwrap();
            s.bodies[g].args = params.len();
            g as i32
        };
        if let Some((n, b)) = &mut p.setter {
            let params = [Param { name: n.clone(), default: None }];
            self.bodies[k].setter = one(self, Kind::Setter, 4, &params, b);
        }
        if let Some(b) = &mut p.getter {
            self.bodies[k].getter = one(self, Kind::Getter, 5, &[], b);
        }
        self.own(k, parent);
    }

    fn class(&mut self, c: &mut Class, parent: usize) {
        let k = self.body(&c.name, 6, parent as i32);
        c.object = Some(k);
        if !c.extends.is_empty() {
            let g = self.body("", 7, k as i32);
            let s = Source { kind: Kind::Super, name: "", params: &[], rest: None, body: &[], extends: &c.extends, base: None };
            self.bodies[g].ins = compile::compile(&s).unwrap();
        }
        let base = c.extends.first().filter(|_| c.extends.len() == 1).cloned();
        for s in &mut c.body {
            match s {
                Stmt::Function(f) => self.function(f, k, base.as_ref()),
                Stmt::Property(p) => self.property(p, k, base.as_ref()),
                Stmt::Class(c) => self.class(c, k),
                s => self.stmt(s, k),
            }
        }
        let s = Source { kind: Kind::Class, name: &c.name, params: &[], rest: None, body: &c.body, extends: &c.extends, base: None };
        self.bodies[k].ins = compile::compile(&s).unwrap();
        self.own(k, parent);
    }

    fn expr(&mut self, e: &mut Expr, k: usize) {
        each_mut(e, &mut |e| {
            if let Expr::Func(f) = e {
                self.function(f, k, None);
            }
        });
    }

    fn stmt(&mut self, s: &mut Stmt, k: usize) {
        walk(s, &mut |n| match n {
            Walk::Expr(Expr::Func(f)) => self.function(f, k, None),
            Walk::Stmt(Stmt::Function(f)) => self.function(f, k, None),
            Walk::Stmt(Stmt::Property(p)) => self.property(p, k, None),
            Walk::Stmt(Stmt::Class(c)) => self.class(c, k),
            _ => {}
        });
    }

    fn list(&mut self, list: &mut [Stmt], k: usize) {
        list.iter_mut().for_each(|s| self.stmt(s, k));
    }
}

/// 编了再反编译出来的源码。
fn again(src: &str) -> Result<String> {
    let mut list = parser::script(src)?;
    let mut b = Build { bodies: Vec::new() };
    let top = b.body("global", 0, -1);
    b.list(&mut list, top);
    let s = Source { kind: Kind::Top, name: "global", params: &[], rest: None, body: &list, extends: &[], base: None };
    b.bodies[top].ins = compile::compile(&s)?;
    let f = File { bodies: &b.bodies, deep: true, verify_named: true, cancel: None, open: RefCell::default(), used: RefCell::default() };
    let out = f.top(top)?;
    assert_eq!(f.used.borrow().len(), b.bodies.len(), "{src}");
    Ok(script(&out))
}

/// 写法一模一样地出来。
fn same(src: &str) {
    let norm = |s: &str| script(&parser::script(s).unwrap());
    assert_eq!(again(src).unwrap_or_else(|e| panic!("{src}: {e:#}")), norm(src), "{src}");
}

/// 函数里的几句。
fn body(src: &str) {
    same(&format!("function f(arg0, arg1) {{ {src} }}"));
}

#[test]
fn expressions() {
    for s in [
        "a = b + c * 2 - -arg0;",
        "a.b[arg0 + 1].c(1, , )(2);",
        "a.b = c = 1;",
        "a += b, c -= 2;",
        "a.b.c++; a[arg1]--; var v0 = a.b++; v0 = ++a.c;",
        "return [1, , [2], %[\"a\" => 1, b => 2]];",
        "x(!a, ~a, typeof a.b, typeof a, delete a.b, #a, $a, +a, int a, real a, string a, isvalid a, a instanceof \"B\", a incontextof b);",
        "invalidate a if b;",
        "a = /x\\/y/gi.test(b);",
        "return <% 01 ff %>;",
        "a <-> b.c; arg0 <-> arg1;",
        "f(...); g(a*, *); (new a.b(1, 2)).c();",
        "&a.b = &c.d; *a = *b;",
        "a[arg0 = 1] = arg1;",
        "\"x\"!; this.a = global.b;",
        "return 1.5e300 + 0x10 + NaN + Infinity + null;",
    ] {
        body(s);
    }
}

#[test]
fn conditions() {
    for s in [
        "a = b && c || d; return !(x || y);",
        "a = b ? c : d; e(a ? b ? 1 : 2 : 3);",
        "if(a == 1 && b != 2 && (c < 3 || d >= 4)) e();",
        "if(!(a && b) || !c) e(); else if(f) g(); else { h(); }",
        "a = b !== void && (c == \"\" && d !== void || c != \"\" && c != e.f);",
        "a = !!b && c > 1;",
        "if((arg0 = a()) > 0 && ++arg1 < 2) b();",
        "a.b(c ? d : e, f && g, !h);",
        "a() if b && c;",
        "if(a ? b : c) d();",
    ] {
        let src = format!("function f(arg0, arg1) {{ {s} }}");
        let once = again(&src).unwrap_or_else(|e| panic!("{s}: {e:#}"));
        assert_eq!(again(&once).unwrap(), once, "{s}");
    }
}

#[test]
fn statements() {
    for s in [
        "for(var v0 = 0, v1 = a.count; v0 < v1; v0++) { if(a[v0]) continue; b(v0); }",
        "while(a) { if(b) break; c(); }",
        "do { a(); if(b) { continue; } c(); } while(d);",
        "for(;;) { if(a) break; b(); }",
        "switch(arg0) { case 1: a(); break; case 2: case 3: b(); default: c(); break; case 4: }",
        "switch(a.b) { case 1: return 2; }",
        "with(a.b) { .c = 1; .d(.e); with(.f) { .g = 2; } }",
        "with(arg0) { a(.b, c); }",
        "try { a(); return 1; } catch(v0) { b(v0.message); } c();",
        "try { for(;;) { try { break; } catch { a(); } } } catch { throw b; }",
        "{ var v0 = 1; a(v0); } { var v0; b(v0); }",
        "function g(arg0) { return arg0; } return g(1);",
        "var v0 = function(arg0 = 1, arg1*) { return arg1; }; debugger; return v0;",
        "if(a) { return; } else { b(); }",
    ] {
        // 没有用的大括号、空的 else 等写法不一定留着：再编一次要不变。
        let src = format!("function f(arg0, arg1) {{ {s} }}");
        let once = again(&src).unwrap_or_else(|e| panic!("{s}: {e:#}"));
        assert_eq!(again(&once).unwrap(), once, "{s}");
    }
    body("for(var v0 = 0; v0 < 3; v0++) { a(v0); }");
    body("switch(arg0) { case 1: a(); break; default: b(); }");
    body("with(a) { .b = 1; .c(); }");
    body("try { a(); } catch(v0) { b(v0); }");
}

#[test]
fn declarations() {
    same(
        "class A extends B {\n\tvar x = 1;\n\tvar y;\n\tfunction A(arg0) { super.B(arg0); }\n\tfunction c(arg0, arg1 = 2, arg2*) { return super.c(arg0, arg2*); }\n\
         \tproperty p { setter(arg0) { x = arg0; } getter { return x; } }\n}\nfunction f(*) { return g(*); }\nproperty q { getter { return 1; } }\nvar z = new A();",
    );
    same("class A extends B, C { function d() { global.C.d(); } }");
}

#[test]
fn bad_code_is_an_error() {
    let mut b = Build { bodies: Vec::new() };
    let top = b.body("global", 0, -1);
    let run = |b: &Build, ins: Vec<Ins>| {
        let mut bodies = b.bodies.clone();
        bodies[top].ins = ins;
        File { bodies: &bodies, deep: true, verify_named: true, cancel: None, open: RefCell::default(), used: RefCell::default() }.top(top)
    };
    let i = |op: &'static str, args: &[Operand]| Ins { op, args: args.to_vec() };
    let end = [i("srv", &[Operand::Reg(0)]), i("ret", &[])];
    assert!(run(&b, vec![]).is_err());
    assert!(run(&b, end.to_vec()).is_ok());
    // 没有值的寄存器、跳到没有意义的地方、编译器不会这样写的。
    for bad in [
        vec![i("spd", &[Operand::Reg(-2), Operand::Const(Konst::Str("a".into())), Operand::Reg(1)])],
        vec![i("jmp", &[Operand::Target(0)])],
        vec![i("extry", &[])],
        vec![i("const", &[Operand::Reg(2), Operand::Const(Konst::Int(1))]), i("throw", &[Operand::Reg(2)])],
    ] {
        assert!(run(&b, [bad, end.to_vec()].concat()).is_err());
    }
}

#[test]
fn big_stack_pool_reentrant_and_analysis_cancel() {
    let bc = compile::compile_source("function add(a, b) { return a + b; }\nvar x = add(1, 2);\n", "pool.tjs").unwrap();
    let s1 = source(&bc).unwrap();
    let s2 = run_on_big_stack(|| source(&bc)).unwrap();
    assert_eq!(s1, s2);
    let ast = decompile_for_analysis(&bc, None).unwrap();
    assert!(!ast.is_empty());
    let task = vnab_core::Task::silent();
    task.cancel();
    let err = decompile_for_analysis(&bc, Some(&task)).unwrap_err();
    assert!(vnab_core::task::is_cancelled(&err), "{err:#}");
}
