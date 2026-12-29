//! Restricted scalar expressions used by the actual Utage condition cells.
use anyhow::{Context, Result, bail, ensure};
use std::collections::BTreeMap;
#[derive(Clone, Debug, PartialEq)]
pub(super) enum Scalar {
    Number(f64),
    Text(String),
    Bool(bool),
}
pub(super) type Vars = BTreeMap<String, Scalar>;
fn split<'a>(s: &'a str, op: &str) -> Option<(&'a str, &'a str)> {
    let mut depth = 0;
    let mut quote = None;
    for (i, c) in s.char_indices() {
        if let Some(q) = quote {
            if c == q {
                quote = None;
            }
            continue;
        }
        if c == '"' || c == '\'' {
            quote = Some(c);
            continue;
        }
        if c == '(' {
            depth += 1;
        } else if c == ')' {
            depth -= 1;
        }
        if depth == 0 && s[i..].starts_with(op) {
            return Some((&s[..i], &s[i + op.len()..]));
        }
    }
    None
}
fn unwrap(s: &str) -> &str {
    let mut s = s.trim();
    loop {
        if !s.starts_with('(') || !s.ends_with(')') {
            break;
        }
        let mut depth = 0;
        let mut outer = true;
        for (i, c) in s.char_indices() {
            if c == '(' {
                depth += 1;
            }
            if c == ')' {
                depth -= 1;
                if depth == 0 && i != s.len() - 1 {
                    outer = false;
                    break;
                }
            }
        }
        if !outer {
            break;
        }
        s = s[1..s.len() - 1].trim();
    }
    s
}
pub(super) fn scalar(s: &str, vars: &Vars) -> Result<Scalar> {
    let s = unwrap(s);
    ensure!(!s.is_empty(), "empty condition operand");
    if s.len() >= 2 && ((s.starts_with('"') && s.ends_with('"')) || (s.starts_with('\'') && s.ends_with('\''))) {
        return Ok(Scalar::Text(s[1..s.len() - 1].to_owned()));
    }
    if s == "true" {
        return Ok(Scalar::Bool(true));
    }
    if s == "false" {
        return Ok(Scalar::Bool(false));
    }
    if let Ok(n) = s.parse::<f64>() {
        ensure!(n.is_finite(), "nonfinite condition");
        return Ok(Scalar::Number(n));
    }
    vars.get(s).cloned().with_context(|| format!("unknown story parameter {s}"))
}
pub(super) fn condition(s: &str, vars: &Vars) -> Result<bool> {
    let s = unwrap(s);
    if let Some((a, b)) = split(s, "||") {
        return Ok(condition(a, vars)? || condition(b, vars)?);
    }
    if let Some((a, b)) = split(s, "&&") {
        return Ok(condition(a, vars)? && condition(b, vars)?);
    }
    for op in ["==", "!=", ">=", "<=", ">", "<"] {
        if let Some((a, b)) = split(s, op) {
            let (a, b) = (scalar(a, vars)?, scalar(b, vars)?);
            return Ok(match op {
                "==" => a == b,
                "!=" => a != b,
                _ => {
                    let (Scalar::Number(a), Scalar::Number(b)) = (a, b) else { bail!("ordered comparison needs numbers") };
                    match op {
                        ">=" => a >= b,
                        "<=" => a <= b,
                        ">" => a > b,
                        _ => a < b,
                    }
                }
            });
        }
    }
    if let Some(s) = s.strip_prefix('!') {
        return Ok(!condition(s, vars)?);
    }
    match scalar(s, vars)? {
        Scalar::Bool(b) => Ok(b),
        Scalar::Number(n) => Ok(n != 0.),
        Scalar::Text(_) => bail!("string is not a boolean expression"),
    }
}
pub(super) fn random(seed: u64, step: u64) -> u64 {
    let mut n = seed.wrapping_add(step.wrapping_mul(0x9e3779b97f4a7c15));
    n = (n ^ (n >> 30)).wrapping_mul(0xbf58476d1ce4e5b9);
    n = (n ^ (n >> 27)).wrapping_mul(0x94d049bb133111eb);
    n ^ (n >> 31)
}
pub(super) fn assign(s: &str, vars: &mut Vars, seed: u64, step: u64) -> Result<()> {
    let (key, value) = s.split_once('=').context("story assignment has no =")?;
    let key = key.trim();
    ensure!(!key.is_empty() && key.len() < 256, "invalid story parameter name");
    let value = value.trim();
    let v = if let Some(args) = value.strip_prefix("Random(").and_then(|s| s.strip_suffix(')')) {
        let (a, b) = args.split_once(',').context("Random needs two bounds")?;
        let a = a.trim().parse::<i32>()?;
        let b = b.trim().parse::<i32>()?;
        ensure!(b >= a && i64::from(b) - i64::from(a) < 1_000_000, "Random bounds invalid");
        Scalar::Number((i64::from(a) + (random(seed, step) % (i64::from(b) - i64::from(a) + 1) as u64) as i64) as f64)
    } else {
        scalar(value, vars)?
    };
    vars.insert(key.to_owned(), v);
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn unknown_conditions_fail_closed_and_logic_short_circuits() {
        let vars = Vars::from([("friendliness".into(), Scalar::Number(349.))]);
        assert!(condition("friendliness < 350", &vars).unwrap());
        assert!(condition("false && missing == 1", &vars).is_ok_and(|b| !b));
        assert!(condition("missing > 0", &vars).is_err());
    }
    #[test]
    fn random_assignments_are_replayable() {
        let mut a = Vars::new();
        let mut b = Vars::new();
        assign("AC07sen1=Random(1,4)", &mut a, 7, 1).unwrap();
        assign("AC07sen1=Random(1,4)", &mut b, 7, 1).unwrap();
        assert_eq!(a, b);
        assert!(condition("AC07sen1>=1 && AC07sen1<=4", &a).unwrap());
    }
}
