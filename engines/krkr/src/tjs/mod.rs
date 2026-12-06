//! TJS2 源码：词法、语法（照引擎的 tjsLex.cpp、tjs.y）。

pub mod ast;
pub mod compile;
pub mod decompile;
pub mod lexer;
pub mod parser;
pub mod print;

#[cfg(test)]
mod tests {
    use super::ast::*;
    use super::parser::{expression, script};

    fn e(s: &str) -> Expr {
        expression(s).unwrap_or_else(|x| panic!("{s}: {x:#}"))
    }

    #[test]
    fn expressions() {
        let sym = |s: &str| Expr::Symbol(s.to_owned());
        let b = Box::new;
        assert_eq!(e("a.default"), Expr::Member(b(sym("a")), "default".into()));
        assert_eq!(e("a ? b : c"), Expr::Cond(b(sym("a")), b(sym("b")), b(sym("c"))));
        assert_eq!(e("(int)a"), Expr::Unary(Unary::Int, b(sym("a"))));
        assert_eq!(e("int a"), e("(int)a"));
        assert_eq!(e("f(a*, *)"), Expr::Call(b(sym("f")), Args::List(vec![Arg::Expand(Some(sym("a"))), Arg::Expand(None)])));
        assert_eq!(e("f(a*b,,1)"), {
            let m = Expr::Binary(Binary::Mul, b(sym("a")), b(sym("b")));
            Expr::Call(b(sym("f")), Args::List(vec![Arg::Plain(Some(m)), Arg::Plain(None), Arg::Plain(Some(Expr::Const(Value::Int(1))))]))
        });
        assert_eq!(e("f(...)"), Expr::Call(b(sym("f")), Args::Omit));
        assert_eq!(e("new a.b(1)"), Expr::New(b(Expr::Member(b(sym("a")), "b".into())), Args::List(vec![Arg::Plain(Some(Expr::Const(Value::Int(1))))])));
        assert_eq!(e("x = /a\\/b/gi"), {
            let r = Expr::RegExp { pattern: "a\\/b".into(), flags: "gi".into() };
            Expr::Assign(None, b(sym("x")), b(r))
        });
        assert_eq!(e("%[a:1, 'b'=>2, ]"), {
            let s = |s: &str| Expr::Const(Value::Str(s.into()));
            Expr::Dict(vec![(s("a"), Expr::Const(Value::Int(1))), (s("b"), Expr::Const(Value::Int(2)))])
        });
        assert_eq!(e("[1,,2]").clone(), Expr::Array(vec![Some(Expr::Const(Value::Int(1))), None, Some(Expr::Const(Value::Int(2)))]));
        assert_eq!(e("[]"), Expr::Array(vec![]));
        assert_eq!(e("a incontextof b"), Expr::Binary(Binary::Incontextof, b(sym("a")), b(sym("b"))));
        assert_eq!(e("!a instanceof 'B'"), {
            let i = Expr::Binary(Binary::Instanceof, b(sym("a")), b(Expr::Const(Value::Str("B".into()))));
            Expr::Unary(Unary::Not, b(i))
        });
        assert_eq!(e("a isvalid"), e("isvalid a"));
        assert_eq!(e("a = b if c"), Expr::If(b(Expr::Assign(None, b(sym("a")), b(sym("b")))), b(sym("c"))));
        assert_eq!(e("<% 01 f2, 3 %>"), Expr::Const(Value::Octet(vec![1, 0xF2, 3])));
        assert_eq!(e("0x10 + 010 + 0b11 + 1.5e1"), e("16 + 8 + 3 + 15.0"));
        assert_eq!(e("0x1.8p1"), Expr::Const(Value::Real(3.0)));
        assert_eq!(e("\"a\\x41\\n\" \"b\""), Expr::Const(Value::Str("aA\nb".into())));
        assert_eq!(e("@\"x&a;y${b+1}\""), e("(\"x\" + string(a) + \"y\" + string(b+1))"));
        assert_eq!(e("@\"\""), e("(\"\")"));
        assert_eq!(e("a <-> b"), Expr::Swap(b(sym("a")), b(sym("b"))));
        for bad in ["", "a +", "f(", "new a", "1 2", "a.", "\"x", "a ? b", "/x"] {
            assert!(expression(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn statements() {
        let s = script(
            "#!x\nclass A extends B, C { var x = 1, y; function A(a, b=2, c*) { super.B(a, *); } property p { getter { return x; } setter(v) { x = v; } } }\n\
             /* a /* b */ */ if(a) b(); else { c(); }\nfor(var i=0;i<3;i++) { if(i) continue; break; }\ndo x++; while(x);\nwhile(1);\n\
             switch(a) { case 1: f(); break; default: g(); }\nwith(a) .b = .c;\ntry { f(); } catch(e) { throw e; }\n\
             @set(Z=2)\n@if(Z==2 && version>1)\nok();\n@endif\n@if(Z==3)\nbad( @if(0) @endif\n@endif\nfunction (){ }();\nreturn;",
        )
        .unwrap();
        assert_eq!(s.len(), 11);
        let Stmt::Class(c) = &s[0] else { panic!() };
        assert_eq!((c.extends.len(), c.body.len()), (2, 3));
        assert!(matches!(&s[9], Stmt::Expr(Expr::Call(..))));
        for bad in ["if(a", "{", "}", "for(;;", "@endif", "@if(1)", "class {}", "var 1;", "break"] {
            assert!(script(bad).is_err(), "{bad}");
        }
    }
}
