//! TJS2 的语法分析（照引擎的 tjs.y）。

use anyhow::{Result, bail, ensure};

use super::ast::*;
use super::lexer::{Lexer, Token};

/// 一份脚本。
pub fn script(src: &str) -> Result<Vec<Stmt>> {
    let mut p = Parser::new(src)?;
    let mut out = Vec::new();
    while p.tok != Token::End {
        out.push(p.at_row(Parser::statement)?);
    }
    Ok(out)
}

/// 一段代码（KAG 的 `exp=` 等）：引擎在末尾补上分号再当脚本读。
pub fn code(src: &str) -> Result<Vec<Stmt>> {
    script(&format!("{src};"))
}

/// 一个式子（`cond=` 等）。
pub fn expression(src: &str) -> Result<Expr> {
    let mut p = Parser::new(src)?;
    let e = p.at_row(Parser::expr)?;
    if p.is(";") {
        p.advance()?;
    }
    ensure!(p.tok == Token::End, "{}", trf!("第 {} 行：式子后面有多余的 {}", "line {}: unexpected {} after the expression", p.lex.row(), p.shown()));
    Ok(e)
}

/// 最深套几层。
const DEPTH: usize = 400;

struct Parser<'a> {
    lex: Lexer<'a>,
    tok: Token,
    depth: usize,
}

const ASSIGN: [(&str, Option<Binary>); 15] = [
    ("=", None),
    ("&=", Some(Binary::BitAnd)),
    ("|=", Some(Binary::BitOr)),
    ("^=", Some(Binary::BitXor)),
    ("-=", Some(Binary::Sub)),
    ("+=", Some(Binary::Add)),
    ("%=", Some(Binary::Mod)),
    ("/=", Some(Binary::Div)),
    ("\\=", Some(Binary::Idiv)),
    ("*=", Some(Binary::Mul)),
    ("||=", Some(Binary::Or)),
    ("&&=", Some(Binary::And)),
    (">>=", Some(Binary::Sar)),
    ("<<=", Some(Binary::Sal)),
    (">>>=", Some(Binary::Sr)),
];

/// 二元运算，从松到紧。
pub const LEVELS: [&[(&str, Binary)]; 10] = [
    &[("||", Binary::Or)],
    &[("&&", Binary::And)],
    &[("|", Binary::BitOr)],
    &[("^", Binary::BitXor)],
    &[("&", Binary::BitAnd)],
    &[("!=", Binary::Ne), ("==", Binary::Eq), ("!==", Binary::DiscNe), ("===", Binary::DiscEq)],
    &[("<", Binary::Lt), (">", Binary::Gt), ("<=", Binary::Le), (">=", Binary::Ge)],
    &[(">>", Binary::Sar), ("<<", Binary::Sal), (">>>", Binary::Sr)],
    &[("+", Binary::Add), ("-", Binary::Sub)],
    &[("%", Binary::Mod), ("/", Binary::Div), ("\\", Binary::Idiv), ("*", Binary::Mul)],
];

pub const PREFIX: [(&str, Unary); 17] = [
    ("!", Unary::Not),
    ("~", Unary::BitNot),
    ("--", Unary::Dec),
    ("++", Unary::Inc),
    ("invalidate", Unary::Invalidate),
    ("isvalid", Unary::Isvalid),
    ("delete", Unary::Delete),
    ("typeof", Unary::Typeof),
    ("#", Unary::Asc),
    ("$", Unary::Chr),
    ("+", Unary::Plus),
    ("-", Unary::Minus),
    ("&", Unary::IgnoreProp),
    ("*", Unary::PropAccess),
    ("int", Unary::Int),
    ("real", Unary::Real),
    ("string", Unary::Str),
];

impl<'a> Parser<'a> {
    fn new(src: &'a str) -> Result<Self> {
        let mut lex = Lexer::new(src);
        let tok = lex.next(false)?;
        Ok(Self { lex, tok, depth: 0 })
    }

    fn at_row<T>(&mut self, f: impl FnOnce(&mut Self) -> Result<T>) -> Result<T> {
        f(self).map_err(|e| {
            let row = self.lex.row();
            e.context(trf!("第 {row} 行", "line {row}"))
        })
    }

    fn advance(&mut self) -> Result<Token> {
        let next = self.lex.next(false)?;
        Ok(std::mem::replace(&mut self.tok, next))
    }

    fn is(&self, m: &str) -> bool {
        matches!(self.tok, Token::Mark(x) if x == m)
    }

    fn eat(&mut self, m: &str) -> Result<bool> {
        let yes = self.is(m);
        if yes {
            self.advance()?;
        }
        Ok(yes)
    }

    fn shown(&self) -> String {
        match &self.tok {
            Token::Mark(m) => (*m).to_owned(),
            Token::Symbol(s) => s.clone(),
            Token::End => tr!("文件末尾", "end of file").to_owned(),
            t => format!("{t:?}"),
        }
    }

    fn expect(&mut self, m: &str) -> Result<()> {
        ensure!(self.is(m), "{}", trf!("这里应当是 {m}，写的是 {}", "expected {m}, found {}", self.shown()));
        self.advance()?;
        Ok(())
    }

    fn symbol(&mut self) -> Result<String> {
        match self.advance()? {
            Token::Symbol(s) => Ok(s),
            t => bail!("{}", trf!("这里应当是名字，写的是 {t:?}", "expected a name, found {t:?}")),
        }
    }

    fn nested<T>(&mut self, f: impl FnOnce(&mut Self) -> Result<T>) -> Result<T> {
        ensure!(self.depth < DEPTH, "{}", tr!("套得太深", "nested too deeply"));
        self.depth += 1;
        let r = f(self);
        self.depth -= 1;
        r
    }

    // ───────────────────────────── 语句 ─────────────────────────────

    fn block(&mut self) -> Result<Vec<Stmt>> {
        self.expect("{")?;
        let mut out = Vec::new();
        while !self.is("}") {
            ensure!(self.tok != Token::End, "{}", tr!("{ 没有配上 }", "missing }"));
            out.push(self.statement()?);
        }
        self.expect("}")?;
        Ok(out)
    }

    fn statement(&mut self) -> Result<Stmt> {
        self.nested(Self::statement_inner)
    }

    fn boxed(&mut self) -> Result<Box<Stmt>> {
        Ok(Box::new(self.statement()?))
    }

    fn statement_inner(&mut self) -> Result<Stmt> {
        let Token::Mark(m) = self.tok else { return self.plain() };
        Ok(match m {
            ";" => {
                self.advance()?;
                Stmt::Empty
            }
            "{" => Stmt::Block(self.block()?),
            "if" => {
                self.advance()?;
                let c = self.paren()?;
                let then = self.boxed()?;
                let other = if self.eat("else")? { Some(self.boxed()?) } else { None };
                Stmt::If(c, then, other)
            }
            "while" => {
                self.advance()?;
                let c = self.paren()?;
                Stmt::While(c, self.boxed()?)
            }
            "do" => {
                self.advance()?;
                let body = self.boxed()?;
                self.expect("while")?;
                let c = self.paren()?;
                self.expect(";")?;
                Stmt::DoWhile(body, c)
            }
            "for" => {
                self.advance()?;
                self.expect("(")?;
                let first = if self.is(";") {
                    None
                } else if self.is("var") || self.is("const") {
                    Some(Box::new(self.var()?))
                } else {
                    Some(Box::new(Stmt::Expr(self.expr()?)))
                };
                self.expect(";")?;
                let cond = if self.is(";") { None } else { Some(self.expr()?) };
                self.expect(";")?;
                let post = if self.is(")") { None } else { Some(self.expr()?) };
                self.expect(")")?;
                Stmt::For(first, cond, post, self.boxed()?)
            }
            "break" | "continue" | "debugger" => {
                self.advance()?;
                self.expect(";")?;
                match m {
                    "break" => Stmt::Break,
                    "continue" => Stmt::Continue,
                    _ => Stmt::Debugger,
                }
            }
            "var" | "const" => {
                let s = self.var()?;
                self.expect(";")?;
                s
            }
            "function" => {
                self.advance()?;
                if matches!(self.tok, Token::Symbol(_)) {
                    let name = self.symbol()?;
                    Stmt::Function(self.function(Some(name))?)
                } else {
                    // 式子里的函数打头的语句。
                    let f = Expr::Func(Box::new(self.function(None)?));
                    let e = self.expr_from(f)?;
                    self.expect(";")?;
                    Stmt::Expr(e)
                }
            }
            "property" => {
                self.advance()?;
                Stmt::Property(self.property()?)
            }
            "class" => {
                self.advance()?;
                let name = self.symbol()?;
                let mut extends = Vec::new();
                if self.eat("extends")? {
                    extends.push(self.assign()?);
                    while self.eat(",")? {
                        extends.push(self.assign()?);
                    }
                }
                Stmt::Class(Class { name, extends, body: self.block()?, object: None })
            }
            "return" => {
                self.advance()?;
                let e = if self.is(";") { None } else { Some(self.expr()?) };
                self.expect(";")?;
                Stmt::Return(e)
            }
            "switch" => {
                self.advance()?;
                let e = self.paren()?;
                Stmt::Switch(e, self.block()?)
            }
            "with" => {
                self.advance()?;
                let e = self.paren()?;
                Stmt::With(e, self.boxed()?)
            }
            "case" => {
                self.advance()?;
                let e = self.expr()?;
                self.expect(":")?;
                Stmt::Case(Some(e))
            }
            "default" => {
                self.advance()?;
                self.expect(":")?;
                Stmt::Case(None)
            }
            "try" => {
                self.advance()?;
                let body = self.boxed()?;
                self.expect("catch")?;
                let mut name = None;
                if self.eat("(")? {
                    if !self.is(")") {
                        name = Some(self.symbol()?);
                    }
                    self.expect(")")?;
                }
                Stmt::Try(body, name, self.boxed()?)
            }
            "throw" => {
                self.advance()?;
                let e = self.expr()?;
                self.expect(";")?;
                Stmt::Throw(e)
            }
            _ => return self.plain(),
        })
    }

    fn plain(&mut self) -> Result<Stmt> {
        let e = self.expr()?;
        self.expect(";")?;
        Ok(Stmt::Expr(e))
    }

    fn paren(&mut self) -> Result<Expr> {
        self.expect("(")?;
        let e = self.expr()?;
        self.expect(")")?;
        Ok(e)
    }

    /// `: 类型`（引擎不管）。
    fn kind(&mut self) -> Result<()> {
        if self.eat(":")? {
            match self.advance()? {
                Token::Symbol(_) | Token::Mark("void" | "int" | "real" | "string" | "octet") => {}
                t => bail!("{}", trf!("这里应当是类型，写的是 {t:?}", "expected a type, found {t:?}")),
            }
        }
        Ok(())
    }

    fn var(&mut self) -> Result<Stmt> {
        self.advance()?;
        let mut out = Vec::new();
        loop {
            let name = self.symbol()?;
            self.kind()?;
            let init = if self.eat("=")? { Some(self.assign()?) } else { None };
            out.push((name, init));
            if !self.eat(",")? {
                return Ok(Stmt::Var(out));
            }
        }
    }

    fn function(&mut self, name: Option<String>) -> Result<Function> {
        let mut f = Function { name, params: Vec::new(), rest: None, body: Vec::new(), object: None };
        if self.eat("(")? {
            while !self.is(")") {
                ensure!(f.rest.is_none(), "{}", tr!("* 只能在最后一个参数", "* is only allowed on the last parameter"));
                if self.eat("*")? {
                    f.rest = Some(Collapse::Unnamed);
                } else {
                    let name = self.symbol()?;
                    self.kind()?;
                    if self.eat("*")? {
                        f.rest = Some(Collapse::Named(name));
                    } else {
                        let default = if self.eat("=")? { Some(self.assign()?) } else { None };
                        f.params.push(Param { name, default });
                    }
                }
                if !self.eat(",")? {
                    break;
                }
            }
            self.expect(")")?;
        }
        self.kind()?;
        f.body = self.block()?;
        Ok(f)
    }

    fn property(&mut self) -> Result<Property> {
        let mut p = Property { name: self.symbol()?, setter: None, getter: None, setter_first: false, object: None };
        self.expect("{")?;
        while !self.is("}") {
            if self.eat("setter")? {
                ensure!(p.setter.is_none(), "{}", tr!("setter 写了两次", "duplicate setter"));
                p.setter_first = p.getter.is_none();
                self.expect("(")?;
                let name = self.symbol()?;
                self.kind()?;
                self.expect(")")?;
                p.setter = Some((name, self.block()?));
            } else {
                self.expect("getter")?;
                ensure!(p.getter.is_none(), "{}", tr!("getter 写了两次", "duplicate getter"));
                if self.eat("(")? {
                    self.expect(")")?;
                }
                self.kind()?;
                p.getter = Some(self.block()?);
            }
        }
        self.expect("}")?;
        Ok(p)
    }

    // ───────────────────────────── 式子 ─────────────────────────────

    fn expr(&mut self) -> Result<Expr> {
        let e = self.comma()?;
        self.tail_if(e)
    }

    /// 从已经读了的第一个因子接着读。
    fn expr_from(&mut self, first: Expr) -> Result<Expr> {
        let e = self.postfix(first)?;
        let e = self.incontext(e)?;
        let e = self.unary_tail(e)?;
        let e = self.binary_from(e, 0)?;
        let e = self.cond_from(e)?;
        let mut e = self.assign_from(e)?;
        while self.eat(",")? {
            e = Expr::Comma(Box::new(e), Box::new(self.assign()?));
        }
        self.tail_if(e)
    }

    fn tail_if(&mut self, e: Expr) -> Result<Expr> {
        if self.eat("if")? {
            return Ok(Expr::If(Box::new(e), Box::new(self.expr()?)));
        }
        Ok(e)
    }

    fn comma(&mut self) -> Result<Expr> {
        let mut e = self.assign()?;
        while self.eat(",")? {
            e = Expr::Comma(Box::new(e), Box::new(self.assign()?));
        }
        Ok(e)
    }

    /// 解析无逗号表达式（`expr_no_comma`）。
    fn assign(&mut self) -> Result<Expr> {
        self.nested(|p| {
            let e = p.cond()?;
            p.assign_from(e)
        })
    }

    fn assign_from(&mut self, e: Expr) -> Result<Expr> {
        if self.eat("<->")? {
            return Ok(Expr::Swap(Box::new(e), Box::new(self.assign()?)));
        }
        if let Token::Mark(m) = self.tok
            && let Some((_, op)) = ASSIGN.iter().find(|a| a.0 == m)
        {
            self.advance()?;
            return Ok(Expr::Assign(*op, Box::new(e), Box::new(self.assign()?)));
        }
        Ok(e)
    }

    fn cond(&mut self) -> Result<Expr> {
        let e = self.binary(0)?;
        self.cond_from(e)
    }

    fn cond_from(&mut self, e: Expr) -> Result<Expr> {
        if !self.eat("?")? {
            return Ok(e);
        }
        let a = self.cond()?;
        self.expect(":")?;
        let b = self.cond()?;
        Ok(Expr::Cond(Box::new(e), Box::new(a), Box::new(b)))
    }

    fn binary(&mut self, level: usize) -> Result<Expr> {
        let e = if level == LEVELS.len() { return self.unary() } else { self.binary(level + 1)? };
        self.binary_at(e, level)
    }

    /// 已经读了最紧的一项：各层依次接。
    fn binary_from(&mut self, mut e: Expr, level: usize) -> Result<Expr> {
        for n in (level..LEVELS.len()).rev() {
            e = self.binary_at(e, n)?;
        }
        Ok(e)
    }

    fn binary_at(&mut self, mut e: Expr, level: usize) -> Result<Expr> {
        while let Token::Mark(m) = self.tok
            && let Some((_, op)) = LEVELS.get(level).and_then(|l| l.iter().find(|o| o.0 == m))
        {
            // `a*` 是展开的实参。
            if m == "*" {
                let back = (self.lex.clone(), self.tok.clone());
                self.advance()?;
                if self.is(",") || self.is(")") {
                    (self.lex, self.tok) = back;
                    return Ok(e);
                }
            } else {
                self.advance()?;
            }
            let b = self.binary(level + 1)?;
            e = Expr::Binary(*op, Box::new(e), Box::new(b));
        }
        Ok(e)
    }

    fn unary(&mut self) -> Result<Expr> {
        self.nested(Self::unary_inner)
    }

    fn unary_inner(&mut self) -> Result<Expr> {
        if let Token::Mark(m) = self.tok {
            if let Some((_, op)) = PREFIX.iter().find(|p| p.0 == m) {
                self.advance()?;
                return Ok(Expr::Unary(*op, Box::new(self.unary()?)));
            }
            if m == "new" {
                self.advance()?;
                let first = self.factor()?;
                return match self.postfix(first)? {
                    Expr::Call(f, args) => Ok(Expr::New(f, args)),
                    _ => bail!("{}", tr!("new 后面应当是调用", "new needs a call")),
                };
            }
            if m == "("
                && let Some(op) = self.cast()?
            {
                return Ok(Expr::Unary(op, Box::new(self.unary()?)));
            }
        }
        let first = self.factor()?;
        let e = self.postfix(first)?;
        let e = self.incontext(e)?;
        self.unary_tail(e)
    }

    /// `(int)` 等。
    fn cast(&mut self) -> Result<Option<Unary>> {
        let back = (self.lex.clone(), self.tok.clone());
        self.advance()?;
        let op = match self.tok {
            Token::Mark("int") => Some(Unary::Int),
            Token::Mark("real") => Some(Unary::Real),
            Token::Mark("string") => Some(Unary::Str),
            _ => None,
        };
        if op.is_some() {
            self.advance()?;
            if self.eat(")")? {
                return Ok(op);
            }
        }
        (self.lex, self.tok) = back;
        Ok(None)
    }

    /// `a isvalid`、`a instanceof b`。
    fn unary_tail(&mut self, e: Expr) -> Result<Expr> {
        if self.eat("isvalid")? {
            return Ok(Expr::Unary(Unary::Isvalid, Box::new(e)));
        }
        if self.eat("instanceof")? {
            return Ok(Expr::Binary(Binary::Instanceof, Box::new(e), Box::new(self.unary()?)));
        }
        Ok(e)
    }

    fn incontext(&mut self, e: Expr) -> Result<Expr> {
        if !self.eat("incontextof")? {
            return Ok(e);
        }
        let first = self.factor()?;
        let b = self.postfix(first)?;
        let b = self.incontext(b)?;
        Ok(Expr::Binary(Binary::Incontextof, Box::new(e), Box::new(b)))
    }

    fn postfix(&mut self, mut e: Expr) -> Result<Expr> {
        loop {
            let Token::Mark(m) = self.tok else { return Ok(e) };
            e = match m {
                "[" => {
                    self.advance()?;
                    let i = self.expr()?;
                    self.expect("]")?;
                    Expr::Index(Box::new(e), Box::new(i))
                }
                "(" => {
                    self.advance()?;
                    let args = self.args()?;
                    Expr::Call(Box::new(e), args)
                }
                "." => Expr::Member(Box::new(e), self.member()?),
                "++" | "--" | "!" => {
                    self.advance()?;
                    let op = match m {
                        "++" => Unary::PostInc,
                        "--" => Unary::PostDec,
                        _ => Unary::Eval,
                    };
                    Expr::Unary(op, Box::new(e))
                }
                _ => return Ok(e),
            };
        }
    }

    /// `.` 后面的名字（保留字也行）。
    fn member(&mut self) -> Result<String> {
        match self.lex.next(true)? {
            Token::Symbol(s) => {
                self.advance()?;
                Ok(s)
            }
            t => bail!("{}", trf!("这里应当是名字，写的是 {t:?}", "expected a name, found {t:?}")),
        }
    }

    fn args(&mut self) -> Result<Args> {
        if self.eat("...")? {
            self.expect(")")?;
            return Ok(Args::Omit);
        }
        let mut list = Vec::new();
        loop {
            if self.is(",") || self.is(")") {
                list.push(Arg::Plain(None));
            } else if self.is("*") && self.bare_star()? {
                list.push(Arg::Expand(None));
            } else {
                let e = self.assign()?;
                list.push(if self.eat("*")? { Arg::Expand(Some(e)) } else { Arg::Plain(Some(e)) });
            }
            if !self.eat(",")? {
                break;
            }
        }
        self.expect(")")?;
        if matches!(list.as_slice(), [Arg::Plain(None)]) {
            list.clear();
        }
        Ok(Args::List(list))
    }

    /// 单独的 `*`。
    fn bare_star(&mut self) -> Result<bool> {
        let back = (self.lex.clone(), self.tok.clone());
        self.advance()?;
        if self.is(",") || self.is(")") {
            return Ok(true);
        }
        (self.lex, self.tok) = back;
        Ok(false)
    }

    fn factor(&mut self) -> Result<Expr> {
        if self.is("/") || self.is("/=") {
            return self.regexp();
        }
        let m = match self.advance()? {
            Token::Const(v) => return Ok(Expr::Const(v)),
            Token::Symbol(s) => return Ok(Expr::Symbol(s)),
            Token::RegExp { pattern, flags } => return Ok(Expr::RegExp { pattern, flags }),
            Token::Mark(m) => m,
            Token::End => bail!("{}", tr!("式子没有写完", "unfinished expression")),
        };
        Ok(match m {
            "this" => Expr::This,
            "super" => Expr::Super,
            "global" => Expr::Global,
            "void" => Expr::Void,
            "function" => Expr::Func(Box::new(self.function(None)?)),
            "(" => {
                if self.is("const") {
                    self.advance()?;
                    self.expect(")")?;
                    return self.constant();
                }
                let e = self.expr()?;
                self.expect(")")?;
                e
            }
            "[" => {
                let mut list = Vec::new();
                loop {
                    list.push(if self.is(",") || self.is("]") { None } else { Some(self.assign()?) });
                    if !self.eat(",")? {
                        break;
                    }
                }
                self.expect("]")?;
                if matches!(list.as_slice(), [None]) {
                    list.clear();
                }
                Expr::Array(list)
            }
            "%" => {
                self.expect("[")?;
                let mut list = Vec::new();
                // 语法允许开头空一项。
                self.eat(",")?;
                while !self.is("]") {
                    list.push(self.pair()?);
                    if !self.eat(",")? {
                        break;
                    }
                }
                self.expect("]")?;
                Expr::Dict(list)
            }
            "." => {
                let Token::Symbol(_) = &self.tok else {
                    // 保留字也行：重新当裸名字读。
                    let Token::Mark(w) = self.tok else { bail!("{}", tr!(". 后面应当是名字", "expected a name after .")) };
                    ensure!(w.starts_with(|c: char| c.is_ascii_alphabetic()), "{}", tr!(". 后面应当是名字", "expected a name after ."));
                    self.advance()?;
                    return Ok(Expr::WithMember(w.to_owned()));
                };
                Expr::WithMember(self.symbol()?)
            }
            m => bail!("{}", trf!("这里不能是 {m}", "unexpected {m}")),
        })
    }

    fn pair(&mut self) -> Result<(Expr, Expr)> {
        if let Token::Symbol(s) = &self.tok {
            let s = s.clone();
            let back = (self.lex.clone(), self.tok.clone());
            self.advance()?;
            if self.eat(":")? {
                return Ok((Expr::Const(Value::Str(s)), self.assign()?));
            }
            (self.lex, self.tok) = back;
        }
        let k = self.assign()?;
        self.expect(",")?;
        Ok((k, self.assign()?))
    }

    /// `(const)` 后面的。
    fn constant(&mut self) -> Result<Expr> {
        if self.eat("[")? {
            let mut list = Vec::new();
            while !self.is("]") {
                list.push(self.constant_item()?);
                if !self.eat(",")? {
                    break;
                }
            }
            self.expect("]")?;
            return Ok(Expr::ConstArray(list));
        }
        self.expect("%")?;
        self.expect("[")?;
        let mut list = Vec::new();
        while !self.is("]") {
            let k = match self.advance()? {
                Token::Const(v) => Expr::Const(v),
                t => bail!("{}", trf!("这里应当是常量，写的是 {t:?}", "expected a constant, found {t:?}")),
            };
            self.expect(",")?;
            list.push((k, self.constant_item()?));
            if !self.eat(",")? {
                break;
            }
        }
        self.expect("]")?;
        Ok(Expr::ConstDict(list))
    }

    fn constant_item(&mut self) -> Result<Expr> {
        if self.is("(") {
            self.advance()?;
            self.expect("const")?;
            self.expect(")")?;
            return self.constant();
        }
        let sign = if self.eat("-")? {
            Some(Unary::Minus)
        } else if self.eat("+")? {
            Some(Unary::Plus)
        } else {
            None
        };
        let v = match self.advance()? {
            Token::Const(v) => Expr::Const(v),
            Token::Mark("void") if sign.is_none() => Expr::Void,
            t => bail!("{}", trf!("这里应当是常量，写的是 {t:?}", "expected a constant, found {t:?}")),
        };
        Ok(match sign {
            Some(op) => Expr::Unary(op, Box::new(v)),
            None => v,
        })
    }
}

impl Parser<'_> {
    /// 因子的位置上是 `/`：正则。
    fn regexp(&mut self) -> Result<Expr> {
        let Token::RegExp { pattern, flags } = self.lex.regexp()? else { bail!("{}", tr!("不是正则", "not a regular expression")) };
        self.tok = self.lex.next(false)?;
        Ok(Expr::RegExp { pattern, flags })
    }
}
