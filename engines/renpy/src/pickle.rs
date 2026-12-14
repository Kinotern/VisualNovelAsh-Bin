//! Non-executing pickle graph reader. Globals, constructors and reductions are
//! inert records; no Python runtime, imports or function calls are involved.
use anyhow::{Context, Result, bail, ensure};
use vnab_core::Task;

pub type Id = usize;
#[derive(Debug)]
pub enum Value {
    None,
    Int(i64),
    Float(f64),
    Bool(bool),
    Str(String),
    Bytes(Vec<u8>),
    Seq(Vec<Id>),
    Dict(Vec<(Id, Id)>),
    Global(String),
    Object { class: Id, args: Id, state: Option<Id>, collection: Option<Id> },
}
pub struct Graph {
    pub values: Vec<Value>,
    pub root: Id,
}
impl Graph {
    pub fn seq(&self, id: Id) -> &[Id] {
        match &self.values[id] {
            Value::Seq(v) => v,
            Value::Object { collection: Some(v), .. } => self.seq(*v),
            _ => &[],
        }
    }
    pub fn pairs(&self, id: Id) -> &[(Id, Id)] {
        match &self.values[id] {
            Value::Dict(v) => v,
            Value::Object { collection: Some(v), .. } => self.pairs(*v),
            _ => &[],
        }
    }
    pub fn string(&self, id: Id) -> Option<&str> {
        self.string_at(id, 0)
    }
    fn string_at(&self, id: Id, depth: usize) -> Option<&str> {
        if depth > 8 {
            return None;
        }
        match &self.values[id] {
            Value::Str(s) | Value::Global(s) => Some(s),
            // Python 2 `str` values are byte strings in protocol 0/2 pickles.
            // DDLC uses UTF-8 for its AST field names and script text.
            Value::Bytes(b) => std::str::from_utf8(b).ok(),
            Value::Object { class, args, .. } if self.string_at(*class, depth + 1)?.ends_with(".PyExpr") => {
                self.seq(*args).first().and_then(|v| self.string_at(*v, depth + 1))
            }
            _ => None,
        }
    }
    pub fn integer(&self, id: Id) -> Option<i64> {
        match self.values[id] {
            Value::Int(n) => Some(n),
            _ => None,
        }
    }
    pub fn class(&self, id: Id) -> &str {
        match &self.values[id] {
            Value::Object { class, .. } => self.string(*class).unwrap_or("?"),
            _ => "",
        }
    }
    pub fn state(&self, id: Id) -> Option<Id> {
        match self.values[id] {
            Value::Object { state, .. } => state,
            _ => None,
        }
    }
    pub fn field(&self, id: Id, name: &str) -> Option<Id> {
        let state = self.state(id)?;
        // Pickle SETITEM may update an existing key. Later state assignments,
        // including slot state, must take precedence over earlier values.
        self.pairs(state)
            .iter()
            .chain(self.seq(state).iter().flat_map(|v| self.pairs(*v)))
            .rev()
            .find_map(|&(k, v)| (self.string(k) == Some(name)).then_some(v))
    }
    pub fn source(&self, id: Id) -> Option<&str> {
        self.string(id).or_else(|| {
            let state = self.state(id)?;
            self.seq(state).get(1).and_then(|v| self.string(*v))
        })
    }
}
struct Reader<'a> {
    data: &'a [u8],
    pos: usize,
    graph: Graph,
    stack: Vec<Option<Id>>,
    memo: Vec<Option<Id>>,
}
impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8]> {
        let end = self.pos.checked_add(n).context("pickle length overflow")?;
        let b = self.data.get(self.pos..end).context("truncated pickle")?;
        self.pos = end;
        Ok(b)
    }
    fn byte(&mut self) -> Result<u8> {
        Ok(self.take(1)?[0])
    }
    fn uint(&mut self, n: usize) -> Result<u64> {
        let mut b = [0; 8];
        b[..n].copy_from_slice(self.take(n)?);
        Ok(u64::from_le_bytes(b))
    }
    fn line(&mut self) -> Result<String> {
        let n = self.data[self.pos..].iter().position(|b| *b == b'\n').context("unterminated pickle line")?;
        let s = std::str::from_utf8(self.take(n)?)?.to_owned();
        self.byte()?;
        Ok(s)
    }
    fn push(&mut self, v: Value) -> Result<()> {
        ensure!(self.graph.values.len() < 2_000_000, "pickle object limit");
        self.graph.values.push(v);
        self.stack.push(Some(self.graph.values.len() - 1));
        Ok(())
    }
    fn pop(&mut self) -> Result<Id> {
        self.stack.pop().flatten().context("pickle stack underflow")
    }
    fn top(&self) -> Result<Id> {
        self.stack.last().copied().flatten().context("pickle missing target")
    }
    fn marked(&mut self) -> Result<Vec<Id>> {
        let at = self.stack.iter().rposition(Option::is_none).context("pickle missing MARK")?;
        let values = self.stack.drain(at + 1..).flatten().collect();
        self.stack.pop();
        Ok(values)
    }
    fn memo_put(&mut self, at: usize) -> Result<()> {
        ensure!(at < 2_000_000, "pickle memo limit");
        let v = self.top()?;
        self.memo.resize(self.memo.len().max(at + 1), None);
        self.memo[at] = Some(v);
        Ok(())
    }
    fn extend(&mut self, values: Vec<Id>, dict: bool) -> Result<()> {
        let id = self.top()?;
        // Collection wrappers keep their identity/state when pickle later BUILDs them.
        let class = self.graph.class(id);
        let wrapper = if dict {
            matches!(class, "collections.defaultdict" | "collections.OrderedDict" | "renpy.revertable.RevertableDict" | "renpy.python.RevertableDict")
        } else {
            matches!(class, "renpy.revertable.RevertableList" | "renpy.python.RevertableList")
        };
        let id = if wrapper {
            let current = match self.graph.values[id] {
                Value::Object { collection, .. } => collection,
                _ => None,
            };
            if let Some(v) = current {
                v
            } else {
                let next = self.graph.values.len();
                ensure!(next < 2_000_000, "pickle object limit");
                self.graph.values.push(if dict { Value::Dict(Vec::new()) } else { Value::Seq(Vec::new()) });
                if let Value::Object { collection, .. } = &mut self.graph.values[id] {
                    *collection = Some(next);
                }
                next
            }
        } else {
            id
        };
        match &mut self.graph.values[id] {
            Value::Seq(v) if !dict => v.extend(values),
            Value::Dict(v) if dict => {
                ensure!(values.len().is_multiple_of(2), "pickle odd dictionary");
                v.extend(values.as_chunks::<2>().0.iter().map(|p| (p[0], p[1])));
            }
            _ => bail!("pickle invalid collection target"),
        }
        Ok(())
    }
}
pub fn parse(data: &[u8], task: &Task) -> Result<Graph> {
    let mut r = Reader { data, pos: 0, graph: Graph { values: Vec::new(), root: 0 }, stack: Vec::new(), memo: Vec::new() };
    for op in 0..20_000_000 {
        if op % 4096 == 0 {
            task.check()?;
        }
        let code = r.byte()?;
        match code {
            0x80 => {
                ensure!(r.byte()? <= 5, "unsupported pickle protocol");
            }
            0x95 => {
                let n = r.uint(8)?;
                ensure!(n <= (data.len() - r.pos) as u64, "truncated pickle frame");
            }
            b'.' => {
                r.graph.root = r.pop()?;
                return Ok(r.graph);
            }
            b'(' => r.stack.push(None),
            b'N' => r.push(Value::None)?,
            0x88 | 0x89 => r.push(Value::Bool(code == 0x88))?,
            b'K' | b'M' | b'J' => {
                let n = r.uint(match code {
                    b'K' => 1,
                    b'M' => 2,
                    _ => 4,
                })?;
                r.push(Value::Int(if code == b'J' { n as i32 as i64 } else { n as i64 }))?;
            }
            0x8a | 0x8b => {
                let n = r.uint(if code == 0x8a { 1 } else { 4 })? as usize;
                ensure!(n <= 8, "pickle integer exceeds 64 bits");
                let b = r.take(n)?;
                let mut wide = [if b.last().is_some_and(|b| b & 128 != 0) { 255 } else { 0 }; 8];
                wide[..n].copy_from_slice(b);
                r.push(Value::Int(i64::from_le_bytes(wide)))?;
            }
            b'I' | b'L' => {
                let s = r.line()?;
                r.push(Value::Int(s.trim_end_matches('L').parse()?))?;
            }
            b'F' => {
                let s = r.line()?;
                r.push(Value::Float(s.parse()?))?;
            }
            b'G' => {
                let b: [u8; 8] = r.take(8)?.try_into()?;
                r.push(Value::Float(f64::from_be_bytes(b)))?;
            }
            0x8c | b'X' | 0x8d | b'U' | b'T' | b'C' | b'B' | 0x8e | 0x96 => {
                let n = r.uint(match code {
                    0x8c | b'U' | b'C' => 1,
                    b'X' | b'T' | b'B' => 4,
                    _ => 8,
                })?;
                ensure!(n <= 128 << 20, "pickle string size limit");
                let b = r.take(n as usize)?;
                let v = if matches!(code, 0x8c | b'X' | 0x8d) { Value::Str(std::str::from_utf8(b)?.into()) } else { Value::Bytes(b.into()) };
                r.push(v)?;
            }
            b']' | b')' | 0x8f => r.push(Value::Seq(Vec::new()))?,
            b'}' => r.push(Value::Dict(Vec::new()))?,
            b'l' | b't' | 0x91 => {
                let v = r.marked()?;
                r.push(Value::Seq(v))?;
            }
            b'd' => {
                let v = r.marked()?;
                ensure!(v.len().is_multiple_of(2), "odd dictionary");
                r.push(Value::Dict(v.as_chunks::<2>().0.iter().map(|p| (p[0], p[1])).collect()))?;
            }
            0x85..=0x87 => {
                let n = (code - 0x84) as usize;
                ensure!(r.stack.len() >= n, "pickle tuple underflow");
                let v = r.stack.drain(r.stack.len() - n..).collect::<Option<Vec<_>>>().context("MARK in tuple")?;
                r.push(Value::Seq(v))?;
            }
            b'a' => {
                let v = r.pop()?;
                r.extend(vec![v], false)?;
            }
            b'e' | 0x90 => {
                let v = r.marked()?;
                r.extend(v, false)?;
            }
            b's' => {
                let v = r.pop()?;
                let k = r.pop()?;
                r.extend(vec![k, v], true)?;
            }
            b'u' => {
                let v = r.marked()?;
                r.extend(v, true)?;
            }
            b'q' | b'r' | b'p' | 0x94 => {
                let at = match code {
                    b'q' => r.uint(1)? as usize,
                    b'r' => r.uint(4)? as usize,
                    b'p' => r.line()?.parse()?,
                    _ => r.memo.len(),
                };
                r.memo_put(at)?;
            }
            b'h' | b'j' | b'g' => {
                let at = match code {
                    b'h' => r.uint(1)? as usize,
                    b'j' => r.uint(4)? as usize,
                    _ => r.line()?.parse()?,
                };
                r.stack.push(Some(r.memo.get(at).copied().flatten().context("invalid pickle memo reference")?));
            }
            b'c' => {
                let module = r.line()?;
                let name = r.line()?;
                r.push(Value::Global(format!("{module}.{name}")))?;
            }
            0x93 => {
                let name = r.pop()?;
                let module = r.pop()?;
                let s = format!("{}.{}", r.graph.string(module).context("invalid pickle module")?, r.graph.string(name).context("invalid pickle name")?);
                r.push(Value::Global(s))?;
            }
            0x81 | b'R' => {
                let args = r.pop()?;
                let class = r.pop()?;
                r.push(Value::Object { class, args, state: None, collection: None })?;
            }
            0x92 => {
                let kwargs = r.pop()?;
                let args = r.pop()?;
                let class = r.pop()?;
                r.push(Value::Object { class, args, state: Some(kwargs), collection: None })?;
            }
            b'b' => {
                let state = r.pop()?;
                let id = r.top()?;
                match &mut r.graph.values[id] {
                    Value::Object { state: s, .. } => *s = Some(state),
                    _ => bail!("pickle BUILD on non-object"),
                }
            }
            b'0' => {
                r.stack.pop().context("pickle POP underflow")?;
            }
            b'1' => {
                r.marked()?;
            }
            b'2' => {
                let id = r.top()?;
                r.stack.push(Some(id));
            }
            _ => bail!("unsupported pickle opcode 0x{code:02X} at 0x{:X}", r.pos - 1),
        }
        ensure!(r.stack.len() <= 1_000_000, "pickle stack limit");
    }
    bail!("pickle instruction limit")
}
