//! Bounded Odin binary nodes. No CLR types are loaded or instantiated.
use super::binary::Reader;
use anyhow::{Context, Result, bail, ensure};
use std::collections::BTreeMap;
#[derive(Clone, Debug)]
pub(super) struct Entry {
    pub name: String,
    pub value: Value,
}
#[derive(Clone, Debug)]
pub(super) enum Value {
    Fields(std::sync::Arc<Vec<Entry>>),
    Array(std::sync::Arc<Vec<Entry>>),
    Text(String),
    Int(i64),
    Bool(bool),
    Null,
}
impl Entry {
    pub fn field(&self, name: &str) -> Result<&Entry> {
        let Value::Fields(fields) = &self.value else { bail!("Odin node is not an object") };
        fields.iter().find(|f| f.name == name).with_context(|| format!("Odin field {name} missing"))
    }
    pub fn array(&self) -> Result<&[Entry]> {
        match &self.value {
            Value::Array(v) => Ok(v),
            Value::Fields(v) => v.iter().find(|e| matches!(e.value, Value::Array(_))).context("Odin array missing")?.array(),
            _ => bail!("Odin value is not a list"),
        }
    }
    pub fn text(&self) -> Result<&str> {
        if let Value::Text(s) = &self.value { Ok(s) } else { bail!("Odin text expected: {}", self.name) }
    }
    pub fn int(&self) -> Result<i64> {
        if let Value::Int(n) = self.value { Ok(n) } else { bail!("Odin integer expected: {}", self.name) }
    }
    pub fn boolean(&self) -> Result<bool> {
        if let Value::Bool(n) = self.value { Ok(n) } else { bail!("Odin bool expected: {}", self.name) }
    }
}
struct Decoder<'a> {
    r: Reader<'a>,
    count: usize,
    refs: BTreeMap<i32, Value>,
}
impl Decoder<'_> {
    fn string(&mut self) -> Result<String> {
        let encoding = self.r.u8()?;
        ensure!(encoding <= 1, "unknown Odin string encoding");
        let n = self.r.count(1)?;
        ensure!(n <= 1_048_576, "Odin string exceeds limit");
        if encoding == 0 {
            Ok(self.r.take(n)?.iter().map(|&b| char::from(b)).collect())
        } else {
            let b = self.r.take(n.checked_mul(2).context("Odin string overflow")?)?;
            String::from_utf16(&b.as_chunks::<2>().0.iter().map(|b| u16::from_le_bytes(*b)).collect::<Vec<_>>()).map_err(Into::into)
        }
    }
    fn i64(&mut self) -> Result<i64> {
        Ok(i64::from_le_bytes(self.r.take(8)?.try_into()?))
    }
    fn typ(&mut self) -> Result<()> {
        match self.r.u8()? {
            47 => {
                self.r.i32()?;
                self.string()?;
            }
            48 => {
                self.r.i32()?;
            }
            46 => {}
            t => bail!("unknown Odin type marker {t}"),
        };
        Ok(())
    }
    fn nodes(&mut self, end: u8, depth: usize) -> Result<Vec<Entry>> {
        ensure!(depth <= 64, "Odin nesting exceeds limit");
        let mut out = Vec::new();
        while self.r.at < self.r.bytes.len() {
            self.count += 1;
            ensure!(self.count <= 65536, "Odin entry count exceeds limit");
            let tag = self.r.u8()?;
            if tag == end {
                return Ok(out);
            }
            let named = matches!(tag, 1 | 3 | 9 | 11 | 13 | 15 | 17 | 19 | 21 | 23 | 25 | 27 | 29 | 31 | 33 | 35 | 37 | 39 | 41 | 43 | 45 | 50);
            let name = if named { self.string()? } else { String::new() };
            let value = match tag {
                1..=4 => {
                    self.typ()?;
                    let reference = if tag <= 2 { Some(self.r.i32()?) } else { None };
                    let value = Value::Fields(self.nodes(5, depth + 1)?.into());
                    if let Some(id) = reference {
                        ensure!(self.refs.insert(id, value.clone()).is_none(), "duplicate Odin reference");
                    }
                    value
                }
                6 => {
                    let n = usize::try_from(self.i64()?).context("negative Odin array")?;
                    ensure!(n <= 65536, "Odin array exceeds limit");
                    let a = self.nodes(7, depth + 1)?;
                    ensure!(a.len() == n, "Odin array count mismatch");
                    Value::Array(a.into())
                }
                8 => {
                    let n = self.r.count(1)?;
                    let stride = usize::try_from(self.r.i32()?)?;
                    self.r.skip(n.checked_mul(stride).context("Odin primitive array overflow")?)?;
                    Value::Null
                }
                9 | 10 => {
                    let id = self.r.i32()?;
                    self.refs.get(&id).cloned().context("unresolved Odin reference")?
                }
                11 | 12 | 23..=26 => Value::Int(self.r.i32()?.into()),
                15..=18 => Value::Int(self.r.u8()?.into()),
                19..=22 | 37 | 38 => Value::Int(self.r.i16()?.into()),
                27..=30 => Value::Int(self.i64()?),
                39 | 40 | 50 | 51 => Value::Text(self.string()?),
                43 | 44 => Value::Bool(self.r.u8()? != 0),
                45 | 46 => Value::Null,
                13 | 14 | 35 | 36 | 41 | 42 => {
                    self.r.skip(16)?;
                    Value::Null
                }
                31 | 32 => {
                    self.r.skip(4)?;
                    Value::Null
                }
                33 | 34 => {
                    self.r.skip(8)?;
                    Value::Null
                }
                _ => bail!("unsupported Odin tag {tag} at {}", self.r.at - 1),
            };
            out.push(Entry { name, value });
        }
        ensure!(end == 49, "unterminated Odin node");
        Ok(out)
    }
}
pub(super) fn parse(bytes: &[u8]) -> Result<Vec<Entry>> {
    ensure!(bytes.len() <= 16 * 1024 * 1024, "Odin payload exceeds limit");
    let mut d = Decoder { r: Reader::new(bytes), count: 0, refs: BTreeMap::new() };
    let nodes = d.nodes(49, 0)?;
    d.r.finish()?;
    Ok(nodes)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rejects_truncated_and_unclosed_nodes() {
        assert!(parse(&[1, 1, 2, 0, 0, 0]).is_err());
        assert!(parse(&[4, 46]).is_err());
        assert!(parse(&[6, 255, 255, 255, 255, 255, 255, 255, 255]).is_err());
    }
}
