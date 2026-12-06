//! 语法树 → TJS2 源码。

use std::fmt::Write as _;

use super::ast::*;
use super::parser::{LEVELS, PREFIX};

/// 一份脚本。
pub fn script(list: &[Stmt]) -> String {
    let mut p = Printer { out: String::new(), depth: 0 };
    p.list(list);
    p.out
}

/// 一个式子。
pub fn expression(e: &Expr) -> String {
    let mut p = Printer { out: String::new(), depth: 0 };
    p.expr(e, 0);
    p.out
}

struct Printer {
    out: String,
    depth: usize,
}

/// 松紧：逗号 0、赋值 1、`?:` 2、二元 3～12、一元 13、incontextof 14、后缀 15。
const ASSIGN: u8 = 1;
const COND: u8 = 2;
const BINARY: u8 = 3;
const UNARY: u8 = 13;
const CONTEXT: u8 = 14;
const POSTFIX: u8 = 15;

fn symbol_of(op: Binary) -> Option<(&'static str, u8)> {
    LEVELS.iter().zip(0u8..).find_map(|(l, n)| l.iter().find(|x| x.1 == op).map(|x| (x.0, BINARY + n)))
}

impl Printer {
    fn indent(&mut self) {
        for _ in 0..self.depth {
            self.out.push('\t');
        }
    }

    /// 声明之间空一行。
    fn list(&mut self, list: &[Stmt]) {
        for (n, s) in list.iter().enumerate() {
            let big = |s: &Stmt| matches!(s, Stmt::Function(_) | Stmt::Class(_) | Stmt::Property(_));
            if n > 0 && (big(s) || list.get(n - 1).is_some_and(big)) {
                self.out.push('\n');
            }
            self.stmt(s);
        }
    }

    fn braces(&mut self, list: &[Stmt]) {
        self.out.push_str("{\n");
        self.depth += 1;
        self.list(list);
        self.depth -= 1;
        self.indent();
        self.out.push('}');
    }

    /// 控制语句的内容：大括号接在后面，单句另起一行。
    fn body(&mut self, s: &Stmt) {
        match s {
            Stmt::Block(b) => {
                self.out.push(' ');
                self.braces(b);
            }
            Stmt::Empty => self.out.push(';'),
            s => {
                self.out.push('\n');
                self.depth += 1;
                self.stmt(s);
                self.depth -= 1;
                // 去掉末尾的换行，由外面补。
                if self.out.ends_with('\n') {
                    self.out.pop();
                }
            }
        }
    }

    fn stmt(&mut self, s: &Stmt) {
        self.indent();
        match s {
            Stmt::Empty => self.out.push(';'),
            Stmt::Expr(e) => {
                // 花括号、函数打头的要括起来。
                let wrap = matches!(first(e), Expr::Func(_) | Expr::Dict(_) | Expr::RegExp { .. });
                if wrap {
                    self.out.push('(');
                }
                self.expr(e, 0);
                self.out.push_str(if wrap { ");" } else { ";" });
            }
            Stmt::Var(list) => {
                self.var(list);
                self.out.push(';');
            }
            Stmt::Function(f) => self.function(f),
            Stmt::Property(p) => self.property(p),
            Stmt::Class(c) => {
                let _ = write!(self.out, "class {}", c.name);
                for (n, e) in c.extends.iter().enumerate() {
                    self.out.push_str(if n == 0 { " extends " } else { ", " });
                    self.expr(e, ASSIGN);
                }
                self.out.push(' ');
                self.braces(&c.body);
            }
            Stmt::Block(b) => self.braces(b),
            Stmt::If(c, a, b) => {
                self.out.push_str("if (");
                self.expr(c, 0);
                self.out.push(')');
                let dangling = b.is_some() && ends_with_if(a);
                if dangling {
                    self.out.push(' ');
                    self.braces(std::slice::from_ref(a));
                } else {
                    self.body(a);
                }
                if let Some(b) = b {
                    if matches!(**a, Stmt::Block(_)) || dangling {
                        self.out.push_str(" else");
                    } else {
                        self.out.push('\n');
                        self.indent();
                        self.out.push_str("else");
                    }
                    if let Stmt::If(..) = **b {
                        self.out.push(' ');
                        let at = self.out.len();
                        self.stmt(b);
                        let rest = self.out.split_off(at);
                        self.out.push_str(rest.trim_start_matches('\t').trim_end_matches('\n'));
                    } else {
                        self.body(b);
                    }
                }
            }
            Stmt::While(c, b) => {
                self.out.push_str("while (");
                self.expr(c, 0);
                self.out.push(')');
                self.body(b);
            }
            Stmt::DoWhile(b, c) => {
                self.out.push_str("do");
                self.body(b);
                if matches!(**b, Stmt::Block(_)) {
                    self.out.push(' ');
                } else {
                    self.out.push('\n');
                    self.indent();
                }
                self.out.push_str("while(");
                self.expr(c, 0);
                self.out.push_str(");");
            }
            Stmt::For(a, c, p, b) => {
                self.out.push_str("for (");
                match a.as_deref() {
                    Some(Stmt::Var(l)) => self.var(l),
                    Some(Stmt::Expr(e)) => self.expr(e, 0),
                    _ => {}
                }
                self.out.push(';');
                if let Some(c) = c {
                    self.out.push(' ');
                    self.expr(c, 0);
                }
                self.out.push(';');
                if let Some(p) = p {
                    self.out.push(' ');
                    self.expr(p, 0);
                }
                self.out.push(')');
                self.body(b);
            }
            Stmt::Switch(e, b) => {
                self.out.push_str("switch (");
                self.expr(e, 0);
                self.out.push_str(") {\n");
                self.depth += 1;
                for s in b {
                    if let Stmt::Case(_) = s {
                        self.stmt(s);
                    } else {
                        self.depth += 1;
                        self.stmt(s);
                        self.depth -= 1;
                    }
                }
                self.depth -= 1;
                self.indent();
                self.out.push('}');
            }
            Stmt::Case(Some(e)) => {
                self.out.push_str("case ");
                self.expr(e, 0);
                self.out.push(':');
            }
            Stmt::Case(None) => self.out.push_str("default:"),
            Stmt::With(e, b) => {
                self.out.push_str("with (");
                self.expr(e, 0);
                self.out.push(')');
                self.body(b);
            }
            Stmt::Try(a, n, b) => {
                self.out.push_str("try");
                self.body(a);
                if matches!(**a, Stmt::Block(_)) {
                    self.out.push(' ');
                } else {
                    self.out.push('\n');
                    self.indent();
                }
                self.out.push_str("catch");
                if let Some(n) = n {
                    let _ = write!(self.out, " ({n})");
                }
                self.body(b);
            }
            Stmt::Throw(e) => {
                self.out.push_str("throw ");
                self.expr(e, 0);
                self.out.push(';');
            }
            Stmt::Return(e) => {
                self.out.push_str("return");
                if let Some(e) = e {
                    self.out.push(' ');
                    self.expr(e, 0);
                }
                self.out.push(';');
            }
            Stmt::Break => self.out.push_str("break;"),
            Stmt::Continue => self.out.push_str("continue;"),
            Stmt::Debugger => self.out.push_str("debugger;"),
        }
        self.out.push('\n');
    }

    fn var(&mut self, list: &[(String, Option<Expr>)]) {
        self.out.push_str("var ");
        for (n, (name, e)) in list.iter().enumerate() {
            if n > 0 {
                self.out.push_str(", ");
            }
            self.out.push_str(name);
            if let Some(e) = e {
                self.out.push_str(" = ");
                self.expr(e, ASSIGN);
            }
        }
    }

    fn function(&mut self, f: &Function) {
        self.out.push_str("function");
        if let Some(n) = &f.name {
            let _ = write!(self.out, " {n}");
        }
        self.out.push('(');
        for (n, p) in f.params.iter().enumerate() {
            if n > 0 {
                self.out.push_str(", ");
            }
            self.out.push_str(&p.name);
            if let Some(d) = &p.default {
                self.out.push_str(" = ");
                self.expr(d, ASSIGN);
            }
        }
        if let Some(c) = &f.rest {
            if !f.params.is_empty() {
                self.out.push_str(", ");
            }
            match c {
                Collapse::Unnamed => self.out.push('*'),
                Collapse::Named(n) => {
                    let _ = write!(self.out, "{n}*");
                }
            }
        }
        self.out.push_str(") ");
        self.braces(&f.body);
    }

    fn property(&mut self, p: &Property) {
        let _ = writeln!(self.out, "property {} {{", p.name);
        self.depth += 1;
        let setter = |s: &mut Self| {
            if let Some((n, b)) = &p.setter {
                s.indent();
                let _ = write!(s.out, "setter({n}) ");
                s.braces(b);
                s.out.push('\n');
            }
        };
        if p.setter_first {
            setter(self);
        }
        if let Some(b) = &p.getter {
            self.indent();
            self.out.push_str("getter() ");
            self.braces(b);
            self.out.push('\n');
        }
        if !p.setter_first {
            setter(self);
        }
        self.depth -= 1;
        self.indent();
        self.out.push('}');
    }

    /// `min`：外面要求多紧。
    fn expr(&mut self, e: &Expr, min: u8) {
        let level = level(e);
        let wrap = level < min;
        if wrap {
            self.out.push('(');
        }
        self.bare(e);
        if wrap {
            self.out.push(')');
        }
    }

    fn bare(&mut self, e: &Expr) {
        match e {
            Expr::Const(v) => self.value(v),
            Expr::Void => self.out.push_str("void"),
            Expr::This => self.out.push_str("this"),
            Expr::Super => self.out.push_str("super"),
            Expr::Global => self.out.push_str("global"),
            Expr::Symbol(s) => self.out.push_str(s),
            Expr::Func(f) => self.function(f),
            Expr::Array(l) => {
                self.out.push('[');
                for (n, e) in l.iter().enumerate() {
                    if n > 0 {
                        self.out.push_str(", ");
                    }
                    match e {
                        Some(e) => self.expr(e, ASSIGN),
                        // 只有一项空的要写出来，不然是空数组。
                        None if l.len() == 1 => self.out.push_str("void"),
                        None => {}
                    }
                }
                self.out.push(']');
            }
            Expr::Dict(l) => {
                self.out.push_str("%[");
                for (n, (k, v)) in l.iter().enumerate() {
                    if n > 0 {
                        self.out.push_str(", ");
                    }
                    self.pair(k, v);
                }
                self.out.push(']');
            }
            Expr::ConstArray(l) => {
                self.out.push_str("(const)[");
                for (n, e) in l.iter().enumerate() {
                    if n > 0 {
                        self.out.push_str(", ");
                    }
                    self.expr(e, ASSIGN);
                }
                self.out.push(']');
            }
            Expr::ConstDict(l) => {
                self.out.push_str("(const)%[");
                for (n, (k, v)) in l.iter().enumerate() {
                    if n > 0 {
                        self.out.push_str(", ");
                    }
                    self.expr(k, ASSIGN);
                    self.out.push_str(", ");
                    self.expr(v, ASSIGN);
                }
                self.out.push(']');
            }
            Expr::RegExp { pattern, flags } => {
                let _ = write!(self.out, "/{pattern}/{flags}");
            }
            Expr::Unary(op, a) => self.unary(*op, a),
            Expr::Binary(Binary::Incontextof, a, b) => {
                self.expr(a, POSTFIX);
                self.out.push_str(" incontextof ");
                self.expr(b, CONTEXT);
            }
            Expr::Binary(Binary::Instanceof, a, b) => {
                self.expr(a, CONTEXT);
                self.out.push_str(" instanceof ");
                self.expr(b, UNARY);
            }
            Expr::Binary(op, a, b) => {
                let Some((s, n)) = symbol_of(*op) else { return };
                self.expr(a, n);
                let _ = write!(self.out, " {s} ");
                self.expr(b, n + 1);
            }
            Expr::Assign(op, l, r) => {
                self.expr(l, COND);
                let s = op.and_then(symbol_of).map_or("", |s| s.0);
                let _ = write!(self.out, " {s}= ");
                self.expr(r, ASSIGN);
            }
            Expr::Swap(a, b) => {
                self.expr(a, COND);
                self.out.push_str(" <-> ");
                self.expr(b, ASSIGN);
            }
            Expr::Cond(c, a, b) => {
                self.expr(c, BINARY);
                self.out.push_str(" ? ");
                self.expr(a, COND);
                self.out.push_str(" : ");
                self.expr(b, COND);
            }
            Expr::Comma(a, b) => {
                self.expr(a, 0);
                self.out.push_str(", ");
                self.expr(b, ASSIGN);
            }
            Expr::If(a, c) => {
                self.expr(a, 0);
                self.out.push_str(" if ");
                self.expr(c, 0);
            }
            Expr::Member(o, n) => {
                self.object(o);
                let _ = write!(self.out, ".{n}");
            }
            Expr::Index(o, k) => {
                self.object(o);
                self.out.push('[');
                self.expr(k, 0);
                self.out.push(']');
            }
            Expr::WithMember(n) => {
                let _ = write!(self.out, ".{n}");
            }
            Expr::Call(c, a) => {
                self.object(c);
                self.args(a);
            }
            Expr::New(c, a) => {
                self.out.push_str("new ");
                self.object(c);
                self.args(a);
            }
        }
    }

    /// 后缀前面的：数前面要括起来（`1.x`）。
    fn object(&mut self, e: &Expr) {
        if matches!(e, Expr::Const(Value::Int(_) | Value::Real(_))) {
            self.out.push('(');
            self.expr(e, 0);
            self.out.push(')');
        } else {
            self.expr(e, POSTFIX);
        }
    }

    fn pair(&mut self, k: &Expr, v: &Expr) {
        match k {
            Expr::Const(Value::Str(s)) if is_name(s) => {
                let _ = write!(self.out, "{s}: ");
            }
            k => {
                self.expr(k, ASSIGN);
                self.out.push_str(" => ");
            }
        }
        self.expr(v, ASSIGN);
    }

    fn unary(&mut self, op: Unary, a: &Expr) {
        match op {
            Unary::PostInc => {
                self.expr(a, POSTFIX);
                self.out.push_str("++");
            }
            Unary::PostDec => {
                self.expr(a, POSTFIX);
                self.out.push_str("--");
            }
            Unary::Eval => {
                self.expr(a, POSTFIX);
                self.out.push('!');
            }
            op => {
                let s = PREFIX.iter().find(|p| p.1 == op).map_or("", |p| p.0);
                self.out.push_str(s);
                // 词后面空一格；`- -a`、`+ +a` 也空开。
                let next = {
                    let mut p = Printer { out: String::new(), depth: self.depth };
                    p.expr(a, UNARY);
                    p.out
                };
                if s.starts_with(|c: char| c.is_ascii_alphabetic()) || next.starts_with(s.chars().next().unwrap_or(' ')) {
                    self.out.push(' ');
                }
                self.out.push_str(&next);
            }
        }
    }

    fn args(&mut self, a: &Args) {
        self.out.push('(');
        match a {
            Args::Omit => self.out.push_str("..."),
            Args::List(l) => {
                for (n, a) in l.iter().enumerate() {
                    if n > 0 {
                        self.out.push_str(", ");
                    }
                    match a {
                        Arg::Plain(Some(e)) => self.expr(e, ASSIGN),
                        // 只有一个没写的实参：写 void，不然是没有实参。
                        Arg::Plain(None) if l.len() == 1 => self.out.push_str("void"),
                        Arg::Plain(None) => {}
                        Arg::Expand(None) => self.out.push('*'),
                        Arg::Expand(Some(e)) => {
                            self.expr(e, UNARY - 1);
                            self.out.push('*');
                        }
                    }
                }
            }
        }
        self.out.push(')');
    }

    fn value(&mut self, v: &Value) {
        match v {
            Value::Null => self.out.push_str("null"),
            Value::Int(n) => {
                let _ = write!(self.out, "{n}");
            }
            Value::Real(f) if f.is_nan() => self.out.push_str("NaN"),
            Value::Real(f) if f.is_infinite() => self.out.push_str(if *f > 0.0 { "Infinity" } else { "-Infinity" }),
            Value::Real(f) => {
                let _ = write!(self.out, "{f:?}");
            }
            Value::Str(s) => quote(s, &mut self.out),
            Value::Octet(b) => {
                self.out.push_str("<%");
                for x in b {
                    let _ = write!(self.out, " {x:02x}");
                }
                self.out.push_str(" %>");
            }
        }
    }
}

/// 式子有多紧。
fn level(e: &Expr) -> u8 {
    match e {
        Expr::Comma(..) | Expr::If(..) => 0,
        Expr::Assign(..) | Expr::Swap(..) => ASSIGN,
        Expr::Cond(..) => COND,
        Expr::Binary(Binary::Incontextof, ..) => CONTEXT,
        Expr::Binary(Binary::Instanceof, ..) => UNARY,
        Expr::Binary(op, ..) => symbol_of(*op).map_or(BINARY, |s| s.1),
        Expr::Unary(Unary::PostInc | Unary::PostDec | Unary::Eval, _) => POSTFIX,
        Expr::Unary(..) | Expr::New(..) => UNARY,
        // 负数写出来是一元的。
        Expr::Const(Value::Int(n)) if *n < 0 => UNARY,
        Expr::Const(Value::Real(f)) if f.is_sign_negative() => UNARY,
        _ => POSTFIX,
    }
}

/// 最左边的式子。
fn first(e: &Expr) -> &Expr {
    match e {
        Expr::Binary(_, a, _) | Expr::Assign(_, a, _) | Expr::Swap(a, _) | Expr::Cond(a, _, _) | Expr::Comma(a, _) | Expr::If(a, _) => first(a),
        Expr::Member(a, _) | Expr::Index(a, _) | Expr::Call(a, _) | Expr::Unary(Unary::PostInc | Unary::PostDec | Unary::Eval, a) => first(a),
        e => e,
    }
}

/// 以没有 else 的 if 结尾。
fn ends_with_if(s: &Stmt) -> bool {
    match s {
        Stmt::If(_, _, None) => true,
        Stmt::If(_, _, Some(b)) => ends_with_if(b),
        Stmt::While(_, b) | Stmt::For(_, _, _, b) | Stmt::With(_, b) => ends_with_if(b),
        Stmt::Try(_, _, b) => ends_with_if(b),
        _ => false,
    }
}

/// 能不能当名字写。
pub fn is_name(s: &str) -> bool {
    let start = |c: char| c.is_alphabetic() || c == '_' || c as u32 > 0x100;
    s.chars().next().is_some_and(start) && s.chars().all(|c| start(c) || c.is_ascii_digit()) && !super::lexer::is_word(s)
}

fn quote(s: &str, out: &mut String) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c.is_control() || matches!(c, '\u{200B}'..='\u{200F}' | '\u{2028}'..='\u{202E}' | '\u{2060}'..='\u{206F}' | '\u{FEFF}') => {
                for u in c.encode_utf16(&mut [0; 2]) {
                    let _ = write!(out, "\\x{u:04x}");
                }
            }
            c => out.push(c),
        }
    }
    out.push('"');
}
