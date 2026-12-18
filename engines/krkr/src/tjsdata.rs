//! 游戏用 `Scripts.evalStorage` 读的数据文件（`.stand`、`.pos` 等）：只是数组、字典、常量的 TJS 式子。
//! 用 TJS 语法分析读，按式子求值；有常量以外的东西（变量、函数调用……）报错。

use anyhow::{Result, bail};

use crate::tjs::ast::{Binary, Expr, Unary, Value as Const};
use crate::tjs::parser::expression;

/// 求出来的值。
#[derive(Debug, Clone, PartialEq)]
pub enum Data {
    Void,
    Int(i64),
    Real(f64),
    Str(String),
    Array(Vec<Data>),
    Dict(Vec<(String, Data)>),
}

impl Data {
    pub fn get(&self, key: &str) -> Option<&Data> {
        match self {
            Data::Dict(d) => d.iter().rev().find(|(k, _)| k == key).map(|x| &x.1),
            _ => None,
        }
    }

    pub fn as_str(&self) -> Option<&str> {
        if let Data::Str(s) = self { Some(s) } else { None }
    }

    pub fn as_int(&self) -> Option<i64> {
        match self {
            Data::Int(n) => Some(*n),
            _ => None,
        }
    }

    /// 真假（TJS 的规则：void、0、空字串是假）。
    pub fn truthy(&self) -> bool {
        match self {
            Data::Void => false,
            Data::Int(n) => *n != 0,
            Data::Real(f) => *f != 0.0,
            Data::Str(s) => !s.is_empty(),
            Data::Array(_) | Data::Dict(_) => true,
        }
    }
}

/// 读一个数据文件的内容。
pub fn parse(src: &str) -> Result<Data> {
    eval(&expression(src.trim_start_matches('\u{FEFF}'))?)
}

fn eval(e: &Expr) -> Result<Data> {
    Ok(match e {
        Expr::Void => Data::Void,
        Expr::Const(c) => match c {
            Const::Null => Data::Void,
            Const::Int(n) => Data::Int(*n),
            Const::Real(f) => Data::Real(*f),
            Const::Str(s) => Data::Str(s.clone()),
            Const::Octet(_) => bail!("{}", tr!("数据文件里有八位组常量，不支持", "octet constants in data files are not supported")),
        },
        Expr::Array(list) => Data::Array(list.iter().map(|x| x.as_ref().map_or(Ok(Data::Void), eval)).collect::<Result<_>>()?),
        Expr::ConstArray(list) => Data::Array(list.iter().map(eval).collect::<Result<_>>()?),
        Expr::Dict(list) | Expr::ConstDict(list) => {
            let pair = |(k, v): &(Expr, Expr)| -> Result<(String, Data)> {
                let key = match eval(k)? {
                    Data::Str(s) => s,
                    Data::Int(n) => n.to_string(),
                    other => bail!("{}", trf!("字典的键不是字串：{other:?}", "dictionary key is not a string: {other:?}")),
                };
                Ok((key, eval(v)?))
            };
            Data::Dict(list.iter().map(pair).collect::<Result<_>>()?)
        }
        Expr::Binary(op @ (Binary::Add | Binary::Sub), left, right) => {
            let (left, right) = (eval(left)?, eval(right)?);
            match (left, right) {
                (Data::Int(a), Data::Int(b)) => {
                    let value = if *op == Binary::Add { a.checked_add(b) } else { a.checked_sub(b) };
                    Data::Int(value.ok_or_else(|| anyhow::anyhow!("constant integer arithmetic overflow"))?)
                }
                (Data::Int(a), Data::Real(b)) => real_sum(*op, a as f64, b)?,
                (Data::Real(a), Data::Int(b)) => real_sum(*op, a, b as f64)?,
                (Data::Real(a), Data::Real(b)) => real_sum(*op, a, b)?,
                _ => bail!("constant addition/subtraction requires numeric operands"),
            }
        }
        Expr::Unary(op, x) => {
            let v = eval(x)?;
            match (op, v) {
                (Unary::Minus, Data::Int(n)) => Data::Int(n.checked_neg().unwrap_or(i64::MIN)),
                (Unary::Minus, Data::Real(f)) => Data::Real(-f),
                (Unary::Plus, v @ (Data::Int(_) | Data::Real(_))) => v,
                (Unary::Int, Data::Int(n)) => Data::Int(n),
                (Unary::Int, Data::Real(f)) => Data::Int(f.trunc() as i64),
                (Unary::Real, Data::Int(n)) => Data::Real(n as f64),
                (Unary::Real, v @ Data::Real(_)) => v,
                (Unary::Str, v @ Data::Str(_)) => v,
                (Unary::Str, Data::Int(n)) => Data::Str(n.to_string()),
                _ => bail!("{}", tr!("数据文件中存在不支持的一元运算", "unsupported unary operation in a data file")),
            }
        }
        _ => bail!("{}", tr!("数据文件中存在非常量表达式", "a data file contains a non-constant expression")),
    })
}

fn real_sum(op: Binary, a: f64, b: f64) -> Result<Data> {
    let result = if op == Binary::Add { a + b } else { a - b };
    anyhow::ensure!(a.is_finite() && b.is_finite() && result.is_finite(), "non-finite constant arithmetic");
    Ok(Data::Real(result))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numeric_constant_offsets_preserve_stand_shape() {
        assert_eq!(parse("%[leveloffset:[[0,-5],[0,0-15]]] ").unwrap(), parse("%[leveloffset:[[0,-5],[0,-15]]]").unwrap());
        assert_eq!(parse("[10-(2+3),1+2,1.5-2,2+0.5]").unwrap(), Data::Array(vec![Data::Int(5), Data::Int(3), Data::Real(-0.5), Data::Real(2.5)]));
        for unsafe_expr in ["[0-offset]", "[0-f()]", "[a=1]", "[a.x-1]", "[9223372036854775807+1]", "[1e308+1e308]"] {
            assert!(parse(unsafe_expr).is_err(), "{unsafe_expr}");
        }
    }

    #[test]
    fn literals() {
        let d = parse("[%[\"filename\"=>\"A\", \"x\"=>-3, \"l\"=>[[0,0],[1,2]]], void]").unwrap();
        let Data::Array(list) = &d else { panic!() };
        assert_eq!((list[0].get("filename").and_then(Data::as_str), list[0].get("x").and_then(Data::as_int)), (Some("A"), Some(-3)));
        assert_eq!(list[1], Data::Void);
        assert_eq!(parse("(const) [\"st01\", 617, 898]").unwrap(), Data::Array(vec![Data::Str("st01".into()), Data::Int(617), Data::Int(898)]));
        assert_eq!(parse("[ string \"a\", int 1, int -3 ]").unwrap(), Data::Array(vec![Data::Str("a".into()), Data::Int(1), Data::Int(-3)]));
        assert!(parse("[f()]").is_err() && parse("[a]").is_err() && parse("[1,").is_err());
    }
}
