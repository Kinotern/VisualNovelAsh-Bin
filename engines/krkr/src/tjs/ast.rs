//! TJS2 的语法树（照引擎的 tjs.y）。

/// 常量。
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum Value {
    Null,
    Int(i64),
    Real(f64),
    Str(String),
    Octet(Vec<u8>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Unary {
    /// `!`
    Not,
    /// `~`
    BitNot,
    /// `--a`
    Dec,
    /// `++a`
    Inc,
    Invalidate,
    Isvalid,
    Delete,
    Typeof,
    /// `#`
    Asc,
    /// `$`
    Chr,
    /// `+`
    Plus,
    /// `-`
    Minus,
    /// `&`
    IgnoreProp,
    /// `*`
    PropAccess,
    Int,
    Real,
    Str,
    /// `a--`
    PostDec,
    /// `a++`
    PostInc,
    /// `a!`
    Eval,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Binary {
    Or,
    And,
    BitOr,
    BitXor,
    BitAnd,
    Ne,
    Eq,
    DiscNe,
    DiscEq,
    Lt,
    Gt,
    Le,
    Ge,
    Sar,
    Sal,
    Sr,
    Add,
    Sub,
    Mod,
    Div,
    Idiv,
    Mul,
    Instanceof,
    Incontextof,
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum Arg {
    /// 空的是没写。
    Plain(Option<Expr>),
    /// `a*`；没有式子的是 `*`。
    Expand(Option<Expr>),
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum Args {
    /// `...`
    Omit,
    List(Vec<Arg>),
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum Expr {
    Const(Value),
    Void,
    This,
    Super,
    Global,
    Symbol(String),
    Func(Box<Function>),
    Array(Vec<Option<Expr>>),
    Dict(Vec<(Expr, Expr)>),
    /// `(const)[…]`、`(const)%[…]`
    ConstArray(Vec<Expr>),
    ConstDict(Vec<(Expr, Expr)>),
    RegExp {
        pattern: String,
        flags: String,
    },
    Unary(Unary, Box<Expr>),
    Binary(Binary, Box<Expr>, Box<Expr>),
    /// 有运算的是 `a += b` 这样的。
    Assign(Option<Binary>, Box<Expr>, Box<Expr>),
    Swap(Box<Expr>, Box<Expr>),
    Cond(Box<Expr>, Box<Expr>, Box<Expr>),
    Comma(Box<Expr>, Box<Expr>),
    /// `a if b`
    If(Box<Expr>, Box<Expr>),
    Member(Box<Expr>, String),
    Index(Box<Expr>, Box<Expr>),
    /// `with` 里的 `.a`
    WithMember(String),
    Call(Box<Expr>, Args),
    New(Box<Expr>, Args),
}

/// 函数的参数。
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Param {
    pub name: String,
    pub default: Option<Expr>,
}

/// 收集其余实参的。
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum Collapse {
    /// `*`
    Unnamed,
    /// `a*`
    Named(String),
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Function {
    /// 没有名字的是式子里的函数。
    pub name: Option<String>,
    pub params: Vec<Param>,
    pub rest: Option<Collapse>,
    pub body: Vec<Stmt>,
    /// 字节码里的对象编号（从源码读的没有）。
    pub object: Option<usize>,
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Property {
    pub name: String,
    /// 参数名和内容。
    pub setter: Option<(String, Vec<Stmt>)>,
    pub getter: Option<Vec<Stmt>>,
    /// `setter` 写在前面。
    pub setter_first: bool,
    pub object: Option<usize>,
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Class {
    pub name: String,
    pub extends: Vec<Expr>,
    pub body: Vec<Stmt>,
    pub object: Option<usize>,
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum Stmt {
    Empty,
    Expr(Expr),
    Var(Vec<(String, Option<Expr>)>),
    Function(Function),
    Property(Property),
    Class(Class),
    Block(Vec<Stmt>),
    If(Expr, Box<Stmt>, Option<Box<Stmt>>),
    While(Expr, Box<Stmt>),
    DoWhile(Box<Stmt>, Expr),
    /// 第一部分是声明或式子。
    For(Option<Box<Stmt>>, Option<Expr>, Option<Expr>, Box<Stmt>),
    Switch(Expr, Vec<Stmt>),
    /// `case` 的式子；没有的是 `default`。
    Case(Option<Expr>),
    With(Expr, Box<Stmt>),
    Try(Box<Stmt>, Option<String>, Box<Stmt>),
    Throw(Expr),
    Return(Option<Expr>),
    Break,
    Continue,
    Debugger,
}

impl Expr {
    /// 里面的每个式子（包括自己），不进函数。
    pub fn each(&self, f: &mut dyn FnMut(&Expr)) {
        f(self);
        let args = |a: &Args, f: &mut dyn FnMut(&Expr)| {
            if let Args::List(l) = a {
                l.iter().for_each(|a| match a {
                    Arg::Plain(Some(e)) | Arg::Expand(Some(e)) => e.each(f),
                    _ => {}
                });
            }
        };
        match self {
            Expr::Array(l) => l.iter().flatten().for_each(|e| e.each(f)),
            Expr::ConstArray(l) => l.iter().for_each(|e| e.each(f)),
            Expr::Dict(l) | Expr::ConstDict(l) => l.iter().for_each(|(k, v)| {
                k.each(f);
                v.each(f);
            }),
            Expr::Unary(_, a) | Expr::Member(a, _) => a.each(f),
            Expr::Binary(_, a, b) | Expr::Assign(_, a, b) | Expr::Swap(a, b) | Expr::Comma(a, b) | Expr::If(a, b) | Expr::Index(a, b) => {
                a.each(f);
                b.each(f);
            }
            Expr::Cond(a, b, c) => [a, b, c].into_iter().for_each(|e| e.each(f)),
            Expr::Call(c, a) | Expr::New(c, a) => {
                c.each(f);
                args(a, f);
            }
            _ => {}
        }
    }
}

impl Stmt {
    /// 里面的每个式子，不进函数、类。
    pub fn each(&self, f: &mut dyn FnMut(&Expr)) {
        match self {
            Stmt::Expr(e) | Stmt::Throw(e) | Stmt::Case(Some(e)) | Stmt::Return(Some(e)) => e.each(f),
            Stmt::Var(l) => l.iter().filter_map(|v| v.1.as_ref()).for_each(|e| e.each(f)),
            Stmt::Block(b) => b.iter().for_each(|s| s.each(f)),
            Stmt::If(c, a, b) => {
                c.each(f);
                a.each(f);
                b.iter().for_each(|s| s.each(f));
            }
            Stmt::While(c, b) | Stmt::DoWhile(b, c) | Stmt::With(c, b) => {
                c.each(f);
                b.each(f);
            }
            Stmt::For(a, c, p, b) => {
                a.iter().for_each(|s| s.each(f));
                c.iter().chain(p).for_each(|e| e.each(f));
                b.each(f);
            }
            Stmt::Switch(c, b) => {
                c.each(f);
                b.iter().for_each(|s| s.each(f));
            }
            Stmt::Try(a, _, b) => {
                a.each(f);
                b.each(f);
            }
            _ => {}
        }
    }
}
