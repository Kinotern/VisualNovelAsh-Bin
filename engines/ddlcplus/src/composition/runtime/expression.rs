//! Only the game's explicit visual constructors are accepted, never reflection.
use super::super::{
    blocks::{array, int},
    placement::scalar,
};
use anyhow::{Context, Result, ensure};
use std::collections::BTreeMap;
use vnab_unity::Value;
#[derive(Debug, Clone)]
pub(super) enum Arg {
    Number(f64),
    Text(String),
    Call(Call),
    Array(Vec<Arg>),
    Namespace,
}
#[derive(Debug, Clone)]
pub(super) struct Call {
    pub name: String,
    pub args: Vec<Arg>,
    pub named: BTreeMap<String, Arg>,
}
impl Call {
    pub fn get(&self, index: usize, name: &str) -> Option<&Arg> {
        self.named.get(name).or_else(|| self.args.get(index))
    }
    pub fn number(&self, index: usize, name: &str, default: f64) -> Result<f64> {
        match self.get(index, name) {
            None => Ok(default),
            Some(Arg::Number(v)) => Ok(*v),
            _ => anyhow::bail!("{}: numeric argument {name} required", self.name),
        }
    }
    pub fn string(&self, index: usize, name: &str) -> Result<&str> {
        match self.get(index, name) {
            Some(Arg::Text(s)) => Ok(s),
            _ => anyhow::bail!("{}: string argument {name} required", self.name),
        }
    }
}
pub(super) fn parse(v: &Value) -> Result<Call> {
    let mut stack = Vec::new();
    let pop_number = |stack: &mut Vec<Arg>| -> Result<f64> {
        if let Some(Arg::Number(n)) = stack.pop() { Ok(n) } else { anyhow::bail!("invalid visual constructor number") }
    };
    for code in array(v, "instructions") {
        let i = usize::try_from(int(code, "argumentIndex"))?;
        match int(code, "type") {
            7 => {
                ensure!(array(v, "constantStrings").get(i).and_then(Value::as_str) == Some("im"), "unverified visual expression variable");
                stack.push(Arg::Namespace);
            }
            20 => {
                ensure!(i <= 16 && stack.len() >= i, "invalid visual array size");
                let args = stack.split_off(stack.len() - i);
                stack.push(Arg::Array(args));
            }
            1 => stack.push(Arg::Number(array(v, "constantFloats").get(i).and_then(scalar).context("visual number missing")?)),
            18 => stack.push(Arg::Text(array(v, "constantStrings").get(i).and_then(Value::as_str).context("visual string missing")?.into())),
            2 => {
                let n = pop_number(&mut stack)?;
                stack.push(Arg::Number(-n))
            }
            8 | 23 => {
                let method = int(code, "type") == 23;
                if method {
                    ensure!(matches!(stack.pop(), Some(Arg::Namespace)), "unverified visual method receiver")
                }
                let named = pop_number(&mut stack)?;
                ensure!(named >= 0. && named <= 16. && named.fract() == 0., "invalid visual named argument count");
                let mut names = BTreeMap::new();
                for _ in 0..named as usize {
                    let value = stack.pop().context("visual named value absent")?;
                    let Some(Arg::Text(name)) = stack.pop() else { anyhow::bail!("visual named key absent") };
                    ensure!(names.insert(name, value).is_none(), "duplicate visual named argument")
                }
                let count = pop_number(&mut stack)?;
                ensure!(count >= 0. && count <= 16. && count.fract() == 0. && stack.len() >= count as usize, "invalid visual argument count");
                let args = stack.split_off(stack.len() - count as usize);
                let name = array(v, "constantStrings").get(i).and_then(Value::as_str).context("visual function missing")?;
                let name = if method {
                    ensure!(["Crop", "FactorScale"].contains(&name), "unverified im method {name}");
                    format!("im.{name}")
                } else {
                    ensure!(["AnimatedMask", "Solid", "RectStatic", "RectCluster"].contains(&name), "unverified visual constructor {name}");
                    name.into()
                };
                stack.push(Arg::Call(Call { name, args, named: names }));
            }
            n => anyhow::bail!("visual expression instruction {n} requires additional evaluation"),
        }
        ensure!(stack.len() <= 64, "visual constructor stack limit");
    }
    ensure!(stack.len() == 1, "invalid visual expression result");
    match stack.pop() {
        Some(Arg::Call(c)) => Ok(c),
        _ => anyhow::bail!("visual expression is not a constructor"),
    }
}
pub(super) fn color(s: &str) -> Result<[f32; 4]> {
    let s = s.strip_prefix('#').context("visual color must be HTML hex")?;
    let s = if s.len() == 3 || s.len() == 4 { s.chars().flat_map(|c| [c, c]).collect::<String>() } else { s.into() };
    ensure!([6, 8].contains(&s.len()) && s.bytes().all(|b| b.is_ascii_hexdigit()), "invalid visual hex color");
    let mut out = [1.; 4];
    for (i, pair) in s.as_bytes().chunks_exact(2).enumerate() {
        out[i] = u8::from_str_radix(std::str::from_utf8(pair)?, 16)? as f32 / 255.
    }
    Ok(out)
}
