use anyhow::{Context, Result, bail, ensure};
use std::collections::BTreeMap;

#[derive(Clone, Debug)]
pub enum Value {
    None,
    Integer(i64),
    Number(f64),
    Literal(String),
    Expression(String),
    Vector(Vec<Value>),
}
impl Value {
    pub fn literal(&self) -> Option<&str> {
        if let Self::Literal(s) = self { Some(s) } else { None }
    }
}
/// Preserve duplicate keys in source order; runtime lookup uses the last value.
#[derive(Clone, Debug, Default)]
pub struct Arguments(pub Vec<(String, Value)>);
impl Arguments {
    pub fn get(&self, key: &str) -> Option<&Value> {
        self.0.iter().rev().find(|(k, _)| k == key).map(|(_, v)| v)
    }
    pub fn iter(&self) -> impl Iterator<Item = &(String, Value)> {
        self.0.iter()
    }
    pub fn keys(&self) -> impl Iterator<Item = &String> {
        self.0.iter().map(|(k, _)| k)
    }
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}
#[derive(Clone, Debug)]
pub enum Operation {
    Call { name: String, args: Arguments },
    Native { hash: u32, args: Vec<Value>, named: Arguments, result: Option<String> },
    Macro { name: String, file: String, label: String, defaults: Arguments },
    Text(String),
    Eval(String),
    Control { name: &'static str, operands: Vec<String> },
    Return,
    Operand(Value),
}
#[derive(Clone, Debug)]
pub struct Instruction {
    pub offset: usize,
    pub operation: Operation,
}

struct Reader<'a> {
    b: &'a [u8],
    p: usize,
    strings: &'a BTreeMap<u32, String>,
}
impl Reader<'_> {
    fn byte(&mut self) -> Result<u8> {
        let b = *self.b.get(self.p).context("truncated opcode operand")?;
        self.p += 1;
        Ok(b)
    }
    fn var(&mut self) -> Result<u32> {
        let mut n = 0;
        for shift in (0..35).step_by(7) {
            let b = self.byte()?;
            ensure!(shift != 28 || b < 16, "BKC variable integer overflow");
            n |= u32::from(b & 127) << shift;
            if b < 128 {
                return Ok(n);
            }
        }
        bail!("BKC variable integer overflow")
    }
    fn string(&mut self) -> Result<String> {
        let id = self.var()?;
        self.strings.get(&id).cloned().with_context(|| format!("invalid constant offset {id}"))
    }
    fn number(&mut self) -> Result<f64> {
        let end = (self.p + 11) & !3;
        let b = self.b.get(end - 8..end).context("truncated BKC double")?;
        self.p = end;
        Ok(f64::from_le_bytes(b.try_into().unwrap()))
    }
    fn value(&mut self, depth: usize) -> Result<Value> {
        ensure!(depth < 8, "BKC vector nesting too deep");
        Ok(match self.byte()? {
            4 => Value::None,
            5 => Value::Integer(-i64::from(self.var()?)),
            8 => Value::Integer(i64::from(self.var()?)),
            13 => Value::Number(self.number()?),
            21 => Value::Literal(self.string()?),
            121 => Value::Expression(self.string()?),
            t @ (55 | 89) => Value::Vector((0..if t == 55 { 2 } else { 4 }).map(|_| self.value(depth + 1)).collect::<Result<_>>()?),
            t => bail!("unsupported BKC parameter type {t:02X}"),
        })
    }
    fn params(&mut self) -> Result<Arguments> {
        let mut out = Arguments::default();
        while self.b.get(self.p) == Some(&34) {
            self.p += 1;
            let key = self.string()?;
            out.0.push((key, self.value(0)?));
        }
        Ok(out)
    }
    fn operation(&mut self, mask: u32) -> Result<Option<Operation>> {
        let op = self.byte()?;
        let control = |name, operands| Some(Operation::Control { name, operands });
        Ok(match op {
            0 | 4 | 17 | 29 | 33 | 66 | 78 | 144 | 233 => None,
            16 => Some(Operation::Call { name: self.string()?, args: self.params()? }),
            25 => Some(Operation::Macro { name: self.string()?, file: self.string()?, label: self.string()?, defaults: self.params()? }),
            9 | 101 | 129 => {
                let end = self.p + 4;
                let hash = crate::archive::u32le(self.b.get(self.p..end).context("truncated BKC native ID")?)? ^ mask;
                self.p = end;
                let result = if op == 129 { Some(self.string()?) } else { None };
                let named = if op == 101 { self.params()? } else { Arguments::default() };
                let mut args = Vec::new();
                if op != 101 {
                    while self.b.get(self.p).is_some_and(|b| matches!(b, 4 | 5 | 8 | 13 | 21 | 121 | 55 | 89)) {
                        args.push(self.value(0)?);
                    }
                }
                Some(Operation::Native { hash, args, named, result })
            }
            23 | 225 => Some(Operation::Eval(self.string()?)),
            234 => Some(Operation::Text(self.string()?)),
            64 => Some(Operation::Return),
            5 | 8 | 13 | 21 | 121 | 55 | 89 => {
                self.p -= 1;
                Some(Operation::Operand(self.value(0)?))
            }
            34 => control("parameter_marker", vec![self.var()?.to_string()]),
            61 => control("conditional", vec![self.var()?.to_string()]),
            81 => control("goto", vec![self.var()?.to_string()]),
            88 => control("endif", vec![self.var()?.to_string()]),
            44 => control("next", vec![self.var()?.to_string()]),
            99 => {
                let expr = self.string()?;
                control("if_skip", vec![expr, self.byte()?.to_string()])
            }
            145 | 122 => {
                let expr = self.string()?;
                control(if op == 145 { "if_false_goto" } else { "if_true_goto" }, vec![expr, self.var()?.to_string()])
            }
            189 | 224 => control(if op == 189 { "for" } else { "for_variant" }, vec![self.string()?, self.string()?]),
            77 => control("foreach", vec![self.string()?, self.string()?, self.var()?.to_string()]),
            49 | 100 => {
                let operands = vec![self.string()?, self.string()?];
                // Call arguments follow the same verified named-parameter encoding.
                let params = self.params()?;
                let mut operands = operands;
                for (k, v) in params.0 {
                    operands.push(format!("{k}={}", super::display::value(&v)));
                }
                control(if op == 49 { "call_script" } else { "jump" }, operands)
            }
            t => bail!("unsupported BKC opcode {t:02X}"),
        })
    }
}

pub fn decode(b: &[u8], strings: &BTreeMap<u32, String>, mask: u32) -> (Vec<Instruction>, Option<String>) {
    let mut reader = Reader { b, p: 0, strings };
    let mut out = Vec::new();
    while reader.p < b.len() {
        let offset = reader.p;
        match reader.operation(mask) {
            Ok(Some(operation)) => out.push(Instruction { offset, operation }),
            Ok(None) => (),
            Err(error) => return (out, Some(format!("0x{offset:04X}: {error:#}"))),
        }
    }
    (out, None)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn typed_native_and_text_keep_exact_boundaries() {
        let strings = BTreeMap::from([(0, "hello".into()), (6, "x + 1".into())]);
        let mut bytes = vec![9];
        bytes.extend(0x08d22e0fu32.to_le_bytes());
        bytes.extend([121, 6, 234, 0, 0]);
        let (rows, warning) = decode(&bytes, &strings, 0);
        assert!(warning.is_none());
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[1].offset, 7);
        assert!(matches!(&rows[1].operation,Operation::Text(s) if s=="hello"));
        let (rows, warning) = decode(&[234, 0, 255, 234, 0], &strings, 0);
        assert_eq!(rows.len(), 1);
        assert!(warning.unwrap().starts_with("0x0002"));
    }
    #[test]
    fn duplicate_macro_keys_are_preserved_and_last_value_is_effective() {
        let strings = BTreeMap::from([(0, "fg".into()), (3, "layer".into())]);
        let (rows, warning) = decode(&[16, 0, 34, 3, 8, 1, 34, 3, 5, 2, 0], &strings, 0);
        assert!(warning.is_none());
        let Operation::Call { args, .. } = &rows[0].operation else { panic!("expected macro call") };
        assert_eq!(args.0.len(), 2);
        assert!(matches!(args.get("layer"), Some(Value::Integer(-2))));
    }
    #[test]
    fn rejects_invalid_varints_and_recursive_vectors() {
        let strings = BTreeMap::new();
        assert!(decode(&[234, 255, 255, 255, 255, 16], &strings, 0).1.is_some());
        let mut bytes = vec![9, 0, 0, 0, 0];
        bytes.extend([55; 10]);
        assert!(decode(&bytes, &strings, 0).1.is_some());
    }
}
