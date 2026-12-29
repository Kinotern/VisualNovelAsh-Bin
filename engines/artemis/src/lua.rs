//! Bounded constant-table reader; does not evaluate Lua or load native code.
use anyhow::{Context, Result, ensure};
#[derive(Clone, Debug)]
pub enum Value {
    Str(String),
    Num(f64),
    Bool,
    Nil,
    Table(Vec<(Option<String>, Value)>),
}
impl Value {
    pub fn fields(&self) -> Option<&[(Option<String>, Value)]> {
        if let Self::Table(v) = self { Some(v) } else { None }
    }
    pub fn get(&self, key: &str) -> Option<&Self> {
        self.fields()?.iter().rev().find(|(k, _)| k.as_deref() == Some(key)).map(|(_, v)| v)
    }
    pub fn text(&self) -> Option<&str> {
        if let Self::Str(s) = self { Some(s) } else { None }
    }
    pub fn int(&self) -> Option<i64> {
        if let Self::Num(n) = self { (n.is_finite() && n.fract() == 0.0 && n.abs() <= i32::MAX as f64).then_some(*n as i64) } else { None }
    }
    pub fn positional(&self) -> Vec<&Self> {
        self.fields().unwrap_or_default().iter().filter(|(k, _)| k.is_none()).map(|(_, v)| v).collect()
    }
}
struct Reader<'a> {
    b: &'a [u8],
    p: usize,
    values: usize,
    depth: usize,
}
fn long_level(bytes: &[u8], at: usize) -> Option<usize> {
    if bytes.get(at) != Some(&b'[') {
        return None;
    }
    let mut end = at + 1;
    while bytes.get(end) == Some(&b'=') {
        end += 1;
    }
    (bytes.get(end) == Some(&b'[')).then_some(end - at - 1)
}
impl Reader<'_> {
    fn ws(&mut self) -> Result<()> {
        loop {
            while self.b.get(self.p).is_some_and(u8::is_ascii_whitespace) {
                self.p += 1;
            }
            if self.b.get(self.p..self.p + 2) != Some(b"--") {
                break;
            }
            self.p += 2;
            if long_level(self.b, self.p).is_some() {
                self.long_range()?;
            } else {
                while self.b.get(self.p).is_some_and(|b| *b != b'\n') {
                    self.p += 1;
                }
            }
        }
        Ok(())
    }
    fn long_range(&mut self) -> Result<std::ops::Range<usize>> {
        let level = long_level(self.b, self.p).context("long string opener missing")?;
        ensure!(level <= 32, "Lua long string delimiter exceeds limit");
        self.p += level + 2;
        if self.b.get(self.p..self.p + 2) == Some(b"\r\n") {
            self.p += 2;
        } else if matches!(self.b.get(self.p), Some(b'\r' | b'\n')) {
            self.p += 1;
        }
        let start = self.p;
        let mut close = vec![b'='; level + 2];
        close[0] = b']';
        close[level + 1] = b']';
        while self.p + close.len() <= self.b.len() {
            if self.b.get(self.p..self.p + close.len()) == Some(close.as_slice()) {
                let end = self.p;
                self.p += close.len();
                return Ok(start..end);
            }
            self.p += 1;
        }
        anyhow::bail!("unterminated Lua long string")
    }
    fn byte(&mut self, c: u8) -> Result<()> {
        self.ws()?;
        ensure!(self.b.get(self.p) == Some(&c), "expected {} at {}", c as char, self.p);
        self.p += 1;
        Ok(())
    }
    fn ident(&mut self) -> Result<String> {
        self.ws()?;
        let a = self.p;
        while self.b.get(self.p).is_some_and(|c| c.is_ascii_alphanumeric() || *c == b'_') {
            self.p += 1;
        }
        ensure!(a < self.p, "identifier missing");
        Ok(std::str::from_utf8(&self.b[a..self.p])?.into())
    }
    fn string(&mut self) -> Result<String> {
        let q = *self.b.get(self.p).context("string missing")?;
        self.p += 1;
        let mut out = Vec::new();
        while let Some(&c) = self.b.get(self.p) {
            self.p += 1;
            if c == q {
                return Ok(String::from_utf8(out)?);
            }
            if c == b'\\' {
                let e = *self.b.get(self.p).context("truncated escape")?;
                self.p += 1;
                out.push(match e {
                    b'n' => b'\n',
                    b'r' => b'\r',
                    b't' => b'\t',
                    b'\\' => b'\\',
                    b'\"' => b'\"',
                    b'\'' => b'\'',
                    _ => anyhow::bail!("unsupported Lua string escape"),
                });
            } else {
                out.push(c)
            }
            ensure!(out.len() <= 1 << 20, "Lua string exceeds limit");
        }
        anyhow::bail!("unterminated Lua string")
    }
    fn skip_string(&mut self) -> Result<()> {
        let q = self.b[self.p];
        self.p += 1;
        while let Some(&c) = self.b.get(self.p) {
            self.p += 1;
            if c == q {
                return Ok(());
            }
            if c == b'\\' {
                ensure!(self.p < self.b.len(), "truncated string");
                self.p += 1;
            }
        }
        anyhow::bail!("unterminated string")
    }
    fn value(&mut self) -> Result<Value> {
        self.ws()?;
        self.values += 1;
        ensure!(self.values <= 500_000, "too many Lua values");
        match *self.b.get(self.p).context("Lua value missing")? {
            b'{' => self.table(),
            b'[' if long_level(self.b, self.p).is_some() => {
                let range = self.long_range()?;
                ensure!(range.len() <= 1 << 20, "Lua string exceeds limit");
                Ok(Value::Str(std::str::from_utf8(&self.b[range])?.to_owned()))
            }
            b'\'' | b'\"' => Ok(Value::Str(self.string()?)),
            b'-' | b'0'..=b'9' => {
                let a = self.p;
                self.p += 1;
                while self.b.get(self.p).is_some_and(|c| c.is_ascii_digit() || matches!(c, b'.' | b'e' | b'E' | b'+' | b'-')) {
                    self.p += 1;
                }
                let v = std::str::from_utf8(&self.b[a..self.p])?.parse::<f64>()?;
                ensure!(v.is_finite(), "nonfinite Lua number");
                Ok(Value::Num(v))
            }
            _ => match self.ident()?.as_str() {
                "true" | "false" => Ok(Value::Bool),
                "nil" => Ok(Value::Nil),
                _ => anyhow::bail!("nonconstant Lua value"),
            },
        }
    }
    fn table(&mut self) -> Result<Value> {
        self.depth += 1;
        ensure!(self.depth <= 32, "Lua nesting limit");
        self.byte(b'{')?;
        let mut rows = Vec::new();
        loop {
            self.ws()?;
            if self.b.get(self.p) == Some(&b'}') {
                self.p += 1;
                break;
            }
            let a = self.p;
            let key = if self.b.get(self.p) == Some(&b'[') {
                self.p += 1;
                let k = self.value()?;
                self.byte(b']')?;
                self.byte(b'=')?;
                Some(match k {
                    Value::Str(s) => s,
                    Value::Num(n) => n.to_string(),
                    _ => anyhow::bail!("invalid Lua key"),
                })
            } else if self.b.get(self.p).is_some_and(|c| c.is_ascii_alphabetic() || *c == b'_') {
                let k = self.ident()?;
                self.ws()?;
                if self.b.get(self.p) == Some(&b'=') {
                    self.p += 1;
                    Some(k)
                } else {
                    self.p = a;
                    None
                }
            } else {
                None
            };
            rows.push((key, self.value()?));
            self.ws()?;
            if matches!(self.b.get(self.p), Some(b',' | b';')) {
                self.p += 1;
            } else {
                ensure!(self.b.get(self.p) == Some(&b'}'), "Lua table separator missing");
            }
        }
        self.depth -= 1;
        Ok(Value::Table(rows))
    }
}
fn reader(source: &str) -> Result<Reader<'_>> {
    ensure!(source.len() <= 16 << 20, "Lua text exceeds limit");
    Ok(Reader { b: source.as_bytes(), p: 0, values: 0, depth: 0 })
}
pub fn document(source: &str, name: &str) -> Result<Value> {
    let mut r = reader(source)?;
    ensure!(r.ident()? == name, "wrong table declaration");
    r.byte(b'=')?;
    let value = r.value()?;
    r.ws()?;
    ensure!(r.p == r.b.len(), "trailing code rejected");
    Ok(value)
}
/// Find a named constant table, ignoring matches inside strings and comments.
pub fn assignment(source: &str, name: &str) -> Result<Option<Value>> {
    let mut r = reader(source)?;
    while r.p < r.b.len() {
        r.ws()?;
        let Some(&c) = r.b.get(r.p) else { break };
        if matches!(c, b'\'' | b'\"') {
            r.skip_string()?;
        } else if c == b'[' && long_level(r.b, r.p).is_some() {
            r.long_range()?;
        } else if c.is_ascii_alphabetic() || c == b'_' {
            let id = r.ident()?;
            r.ws()?;
            if id == name && r.b.get(r.p) == Some(&b'=') {
                r.p += 1;
                r.ws()?;
                if r.b.get(r.p) == Some(&b'{') {
                    return Ok(Some(r.value()?));
                }
            }
        } else {
            r.p += 1;
        }
    }
    Ok(None)
}
/// Read an explicit string field such as a generated configuration's public game title.
pub fn string_assignment(source: &str, name: &str) -> Result<Option<String>> {
    let mut r = reader(source)?;
    while r.p < r.b.len() {
        r.ws()?;
        let Some(&c) = r.b.get(r.p) else { break };
        if matches!(c, b'\'' | b'"') {
            r.skip_string()?;
        } else if c == b'[' && long_level(r.b, r.p).is_some() {
            r.long_range()?;
        } else if c.is_ascii_alphabetic() || c == b'_' {
            let id = r.ident()?;
            r.ws()?;
            if id == name && r.b.get(r.p) == Some(&b'=') {
                r.p += 1;
                r.ws()?;
                if (matches!(r.b.get(r.p), Some(b'\'' | b'"')) || long_level(r.b, r.p).is_some())
                    && let Value::Str(value) = r.value()?
                {
                    return Ok(Some(value));
                }
            }
        } else {
            r.p += 1;
        }
    }
    Ok(None)
}
/// Read complete literal commands of a requested tag; malformed records fail explicitly.
pub fn commands(source: &str, tag: &str) -> Result<Vec<Value>> {
    let mut r = reader(source)?;
    let mut out = Vec::new();
    while r.p < r.b.len() {
        r.ws()?;
        let Some(&c) = r.b.get(r.p) else { break };
        if matches!(c, b'\'' | b'\"') {
            r.skip_string()?;
        } else if c == b'[' && long_level(r.b, r.p).is_some() {
            r.long_range()?;
        } else if c == b'{' {
            let a = r.p;
            r.p += 1;
            r.ws()?;
            let tagged = r.b.get(r.p).is_some_and(|q| {
                matches!(*q, b'\'' | b'"') && r.b.get(r.p + 1..r.p + 1 + tag.len()) == Some(tag.as_bytes()) && r.b.get(r.p + tag.len() + 1) == Some(q)
            });
            if tagged {
                r.p = a;
                out.push(r.value()?);
                ensure!(out.len() <= 100_000, "too many Lua commands");
            } else {
                r.p = a + 1;
            }
        } else {
            r.p += 1;
        }
    }
    Ok(out)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn long_strings_and_comments_are_data_not_commands() {
        let source = r#"--[=[ {"fg",file="comment"} ]=]
            ast={ [[{ "fg", file="not code" } ' ]], [=[ "unterminated short quote ]=], {"fg",file=[=[body]=]}}"#;
        let records = commands(source, "fg").unwrap();
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].get("file").unwrap().text(), Some("body"));
    }
    #[test]
    fn literal_game_title_ignores_quoted_and_commented_lookalikes() {
        let source = "-- gametitle='wrong'\na=\"gametitle='wrong'\";lang={gametitle='NUKITASHI2'}";
        assert_eq!(string_assignment(source, "gametitle").unwrap().as_deref(), Some("NUKITASHI2"));
        assert_eq!(string_assignment("lang={gametitle=get_title()}", "gametitle").unwrap(), None);
    }
    #[test]
    fn reads_literals_without_executing_code() {
        let v = assignment("-- x={}\nother='x={}'\nx = {['a-b']={1,2,\"ok\"},p={x=-5,y=2.5}}; os.execute('unused')", "x").unwrap().unwrap();
        assert_eq!(v.get("a-b").unwrap().positional().len(), 3);
        assert_eq!(v.get("p").unwrap().get("x").unwrap().int(), Some(-5));
        assert!(assignment("x={os.execute('bad')}", "x").is_err());
    }
    #[test]
    fn commands_ignore_quoted_text() {
        let v = commands(r#"ast={ {"text", "{\\\"fg\\\", file=bad}"}, {"fg",file="body",x=-1}, {"fg",mode=-1}}"#, "fg").unwrap();
        assert_eq!(v.len(), 2);
        assert_eq!(v[0].get("file").unwrap().text(), Some("body"));
    }
}
