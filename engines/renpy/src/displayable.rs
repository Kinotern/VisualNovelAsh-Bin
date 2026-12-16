//! Safe extraction of static Ren'Py image expressions.
//!
//! This module only inspects the inert pickle graph and parses a tiny subset
//! of Python literal syntax. It never evaluates script or pickle content.
use crate::pickle::{Graph, Id, Value};
use anyhow::{Result, bail, ensure};

const MAX_EXPR_BYTES: usize = 64 * 1024;
const MAX_PARTS: usize = 256;
const MAX_DIMENSION: u32 = 32_768;
const MAX_PIXELS: u64 = 64 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Recipe {
    pub canvas: (u32, u32),
    pub parts: Vec<Part>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Part {
    pub path: String,
    pub x: i32,
    pub y: i32,
}

/// Returns image name and safe static expression pairs found in an AST graph.
pub fn image_expressions(g: &Graph) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for (id, value) in g.values.iter().enumerate() {
        if !matches!(value, Value::Object { .. }) || g.class(id).rsplit('.').next() != Some("Image") {
            continue;
        }
        let Some(name_id) = g.field(id, "imgname") else { continue };
        let name = g.seq(name_id).iter().filter_map(|&v| g.string(v)).collect::<Vec<_>>().join(" ");
        if name.is_empty() {
            continue;
        }

        if let Some(expression) = image_expression(g, id) {
            out.push((name, expression));
        }
    }
    out
}

/// Extract a single Image node's source expression, preferring its code field
/// and accepting ATL only when it is strictly static.
pub fn image_expression(g: &Graph, id: Id) -> Option<String> {
    if g.class(id).rsplit('.').next() != Some("Image") {
        return None;
    }
    let expression = g
        .field(id, "code")
        .and_then(|v| g.source(v))
        .filter(|s| !s.trim().is_empty() && s.len() <= MAX_EXPR_BYTES)
        .map(str::to_owned)
        .or_else(|| static_atl_expression(g, g.field(id, "atl")?))?;
    (expression.len() <= MAX_EXPR_BYTES).then_some(expression)
}

fn is_none(g: &Graph, id: Id) -> bool {
    matches!(g.values.get(id), Some(Value::None))
}
fn empty_collection(g: &Graph, id: Id) -> bool {
    match g.values.get(id) {
        Some(Value::Seq(items)) => items.is_empty(),
        Some(Value::Object { collection: Some(_), .. }) => g.seq(id).is_empty(),
        _ => false,
    }
}

/// Accept only one non-animated RawMultipurpose expression in a RawBlock.
fn static_atl_expression(g: &Graph, atl: Id) -> Option<String> {
    if g.class(atl).rsplit('.').next() != Some("RawBlock") {
        return None;
    }
    if let Some(animation) = g.field(atl, "animation")
        && !matches!(g.values.get(animation), Some(Value::Bool(false)))
    {
        return None;
    }
    let statements = g.field(atl, "statements")?;
    let [statement] = g.seq(statements) else {
        return None;
    };
    let statement = *statement;
    if g.class(statement).rsplit('.').next() != Some("RawMultipurpose") {
        return None;
    }
    if let Some(revolution) = g.field(statement, "revolution")
        && !is_none(g, revolution)
    {
        return None;
    }
    if let Some(circles) = g.field(statement, "circles") {
        let numeric_zero = match g.values.get(circles) {
            Some(Value::Int(0)) => true,
            Some(Value::Float(value)) => *value == 0.0,
            _ => false,
        };
        if !numeric_zero && g.source(circles) != Some("0") {
            return None;
        }
    }
    if !is_none(g, g.field(statement, "warper")?) {
        return None;
    }
    let duration = g.field(statement, "duration")?;
    let zero = match g.values.get(duration) {
        Some(Value::Int(0)) => true,
        Some(Value::Float(n)) => *n == 0.0,
        _ => g.source(duration).is_some_and(|s| matches!(s.trim(), "0" | "0.0" | "0." | "+0" | "+0.0")),
    };
    if !is_none(g, duration) && !zero {
        return None;
    }
    // This class default is None and may be omitted from instance state.
    if g.field(statement, "warp_function").is_some_and(|value| !is_none(g, value)) {
        return None;
    }
    for key in ["properties", "splines"] {
        let value = g.field(statement, key)?;
        if !empty_collection(g, value) {
            return None;
        }
    }
    let expressions = g.field(statement, "expressions")?;
    let [pair] = g.seq(expressions) else {
        return None;
    };
    let pair = g.seq(*pair);
    let [expr, with_clause] = pair else {
        return None;
    };
    if !is_none(g, *with_clause) {
        return None;
    }
    let source = g.source(*expr)?;
    (source.len() <= MAX_EXPR_BYTES).then(|| source.to_owned())
}

/// Parse a literal `im.Composite((w, h), (x, y), "path", ...)` expression.
/// `Ok(None)` means the expression is not an im.Composite call; malformed or
/// unsafe composites return an error.
pub fn parse_composite(expr: &str) -> Result<Option<Recipe>> {
    ensure!(expr.len() <= MAX_EXPR_BYTES, "image expression too long");
    let mut p = Parser::new(expr);
    p.ws();
    let is_composite = if p.keyword("im") {
        p.ws();
        if !p.byte(b'.') {
            return Ok(None);
        }
        p.ws();
        p.keyword("Composite")
    } else {
        p.keyword("Composite")
    };
    if !is_composite {
        return Ok(None);
    }
    p.ws();
    if !p.byte(b'(') {
        return Ok(None);
    }

    let (w, h) = p.pair_u32()?;
    ensure!(w > 0 && h > 0, "composite dimensions must be positive");
    ensure!(w <= MAX_DIMENSION && h <= MAX_DIMENSION, "composite dimension limit");
    ensure!((w as u64) * (h as u64) <= MAX_PIXELS, "composite pixel limit");

    let mut parts = Vec::new();
    loop {
        p.ws();
        if p.byte(b')') {
            break;
        }
        ensure!(p.byte(b','), "expected comma after composite canvas");
        p.ws();
        if p.byte(b')') {
            break;
        }
        ensure!(parts.len() < MAX_PARTS, "composite part limit");
        let (x, y) = p.pair_i32()?;
        p.ws();
        ensure!(p.byte(b','), "expected component path");
        p.ws();
        let path = p.string_literal()?;
        ensure!(!path.is_empty() && !path.contains('\0'), "invalid component path");
        parts.push(Part { path, x, y });
    }
    p.ws();
    ensure!(p.eof(), "trailing data after im.Composite expression");
    ensure!(!parts.is_empty(), "composite has no parts");
    Ok(Some(Recipe { canvas: (w, h), parts }))
}

/// Parse a standalone quoted path literal, without evaluating Python.
pub fn parse_path(expr: &str) -> Option<String> {
    if expr.len() > MAX_EXPR_BYTES {
        return None;
    }
    let mut p = Parser::new(expr);
    p.ws();
    let s = p.string_literal().ok()?;
    p.ws();
    (p.eof() && !s.is_empty() && !s.contains('\0')).then_some(s)
}

struct Parser<'a> {
    bytes: &'a [u8],
    at: usize,
}
impl<'a> Parser<'a> {
    fn new(s: &'a str) -> Self {
        Self { bytes: s.as_bytes(), at: 0 }
    }
    fn eof(&self) -> bool {
        self.at == self.bytes.len()
    }
    fn ws(&mut self) {
        while self.bytes.get(self.at).is_some_and(|b| b.is_ascii_whitespace()) {
            self.at += 1;
        }
    }
    fn byte(&mut self, b: u8) -> bool {
        if self.bytes.get(self.at) == Some(&b) {
            self.at += 1;
            true
        } else {
            false
        }
    }
    fn keyword(&mut self, s: &str) -> bool {
        if self.bytes.get(self.at..self.at + s.len()) == Some(s.as_bytes())
            && self.bytes.get(self.at + s.len()).is_none_or(|b| !b.is_ascii_alphanumeric() && *b != b'_')
        {
            self.at += s.len();
            true
        } else {
            false
        }
    }
    fn integer(&mut self) -> Result<i64> {
        self.ws();
        let start = self.at;
        if self.bytes.get(self.at).is_some_and(|b| *b == b'+' || *b == b'-') {
            self.at += 1;
        }
        let digits = self.at;
        while self.bytes.get(self.at).is_some_and(|b| b.is_ascii_digit()) {
            self.at += 1;
        }
        ensure!(digits < self.at, "expected integer literal");
        let s = std::str::from_utf8(&self.bytes[start..self.at])?;
        s.parse::<i64>().map_err(Into::into)
    }
    fn pair_i32(&mut self) -> Result<(i32, i32)> {
        ensure!(self.byte(b'('), "expected coordinate tuple");
        let x = self.integer()?;
        self.ws();
        ensure!(self.byte(b','), "expected coordinate comma");
        let y = self.integer()?;
        self.ws();
        ensure!(self.byte(b')'), "expected coordinate tuple close");
        Ok((i32::try_from(x)?, i32::try_from(y)?))
    }
    fn pair_u32(&mut self) -> Result<(u32, u32)> {
        ensure!(self.byte(b'('), "expected canvas tuple");
        let w = self.integer()?;
        self.ws();
        ensure!(self.byte(b','), "expected canvas comma");
        let h = self.integer()?;
        self.ws();
        ensure!(self.byte(b')'), "expected canvas tuple close");
        Ok((u32::try_from(w)?, u32::try_from(h)?))
    }
    fn string_literal(&mut self) -> Result<String> {
        self.ws();
        let quote = *self.bytes.get(self.at).ok_or_else(|| anyhow::anyhow!("expected string literal"))?;
        ensure!(quote == b'\'' || quote == b'"', "expected string literal");
        self.at += 1;
        let mut out = String::new();
        loop {
            let b = *self.bytes.get(self.at).ok_or_else(|| anyhow::anyhow!("unterminated string literal"))?;
            self.at += 1;
            if b == quote {
                break;
            }
            if b == b'\\' {
                let e = *self.bytes.get(self.at).ok_or_else(|| anyhow::anyhow!("incomplete string escape"))?;
                self.at += 1;
                match e {
                    b'\\' => out.push('\\'),
                    b'\'' => out.push('\''),
                    b'"' => out.push('"'),
                    b'n' => out.push('\n'),
                    b'r' => out.push('\r'),
                    b't' => out.push('\t'),
                    b'x' => out.push(char::from(self.hex_byte()?)),
                    _ => bail!("unsupported string escape"),
                }
            } else if b < 0x80 {
                out.push(b as char);
            } else {
                self.at -= 1;
                let tail = std::str::from_utf8(&self.bytes[self.at..])?;
                let ch = tail.chars().next().ok_or_else(|| anyhow::anyhow!("invalid UTF-8 string"))?;
                self.at += ch.len_utf8();
                out.push(ch);
            }
        }
        Ok(out)
    }
    fn hex_byte(&mut self) -> Result<u8> {
        let a = *self.bytes.get(self.at).ok_or_else(|| anyhow::anyhow!("short hex escape"))?;
        let b = *self.bytes.get(self.at + 1).ok_or_else(|| anyhow::anyhow!("short hex escape"))?;
        self.at += 2;
        let digit = |v: u8| -> Option<u8> {
            match v {
                b'0'..=b'9' => Some(v - b'0'),
                b'a'..=b'f' => Some(v - b'a' + 10),
                b'A'..=b'F' => Some(v - b'A' + 10),
                _ => None,
            }
        };
        digit(a).zip(digit(b)).map(|(a, b)| a * 16 + b).ok_or_else(|| anyhow::anyhow!("invalid hex escape"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::Context;

    fn add(g: &mut Graph, value: Value) -> Id {
        g.values.push(value);
        g.values.len() - 1
    }
    fn object(g: &mut Graph, class: &str, fields: &[(&str, Id)]) -> Id {
        let class = add(g, Value::Global(class.into()));
        let args = add(g, Value::Seq(Vec::new()));
        let mut pairs = Vec::new();
        for (key, value) in fields {
            let key = add(g, Value::Str((*key).into()));
            pairs.push((key, *value));
        }
        let state = add(g, Value::Dict(pairs));
        add(g, Value::Object { class, args, state: Some(state), collection: None })
    }

    fn static_atl_graph() -> (Graph, Id) {
        let mut g = Graph { values: Vec::new(), root: 0 };
        let none = add(&mut g, Value::None);
        let empty = add(&mut g, Value::Seq(Vec::new()));
        let expr = add(&mut g, Value::Str("im.Composite((10, 10), (0, 0), 'sayori/a.png')".into()));
        let pair = add(&mut g, Value::Seq(vec![expr, none]));
        let expressions = add(&mut g, Value::Seq(vec![pair]));
        let circles = add(&mut g, Value::Str("0".into()));
        let multipurpose = object(
            &mut g,
            "renpy.atl.RawMultipurpose",
            &[("expressions", expressions), ("warper", none), ("duration", none), ("circles", circles), ("properties", empty), ("splines", empty)],
        );
        let statements = add(&mut g, Value::Seq(vec![multipurpose]));
        let atl = object(&mut g, "renpy.atl.RawBlock", &[("statements", statements)]);
        let name_a = add(&mut g, Value::Str("sayori".into()));
        let name_b = add(&mut g, Value::Str("1".into()));
        let name = add(&mut g, Value::Seq(vec![name_a, name_b]));
        let image = object(&mut g, "renpy.ast.Image", &[("imgname", name), ("code", none), ("atl", atl)]);
        g.root = image;
        (g, image)
    }

    #[test]
    fn parses_literal_composite_and_negative_offsets() -> Result<()> {
        let r = parse_composite(r#"im.Composite((960, 960), (0, 0), "natsuki/2bl.png", (-12, 4), 'natsuki/face\'s.png')"#)
            .context("parse test composite")?
            .context("expected composite recipe")?;
        assert_eq!(r.canvas, (960, 960));
        assert_eq!(r.parts, vec![Part { path: "natsuki/2bl.png".into(), x: 0, y: 0 }, Part { path: "natsuki/face's.png".into(), x: -12, y: 4 },]);
        let bare = parse_composite("Composite((2, 2), (0, 0), 'x')")?.context("expected bare Composite recipe")?;
        assert_eq!(bare.parts[0].path, "x");
        Ok(())
    }

    #[test]
    fn rejects_dynamic_or_malformed_composites() -> Result<()> {
        for s in [
            "im.Composite((960, 960), (0, 0), get_path())",
            "im.Composite((960, 960), (0, 0), 'x', (1, 2))",
            "im.Composite((960, 960), (0, 0), 'x'); run()",
            "im.Composite((999999, 960), (0, 0), 'x')",
        ] {
            assert!(parse_composite(s).is_err(), "accepted {s}");
        }
        assert_eq!(parse_composite("im.Scale('x', 10, 10)")?, None);
        Ok(())
    }

    #[test]
    fn path_parser_requires_one_literal() {
        assert_eq!(parse_path(" 'images/a.png' ").as_deref(), Some("images/a.png"));
        assert_eq!(parse_path("path('images/a.png')"), None);
        assert_eq!(parse_path("'a' + 'b'"), None);
    }

    #[test]
    fn extracts_only_static_single_statement_atl() -> Result<()> {
        let (g, image) = static_atl_graph();
        let expression = image_expression(&g, image).context("expected static ATL expression")?;
        assert_eq!(expression, "im.Composite((10, 10), (0, 0), 'sayori/a.png')");
        assert_eq!(image_expressions(&g), vec![("sayori 1".into(), expression)]);
        Ok(())
    }

    #[test]
    fn zero_duration_is_static_but_nonliteral_timing_is_not() -> Result<()> {
        for (duration, accepted) in [
            (Value::Int(0), true),
            (Value::Float(0.0), true),
            (Value::Str("0".into()), true),
            (Value::Str("0.5".into()), false),
            (Value::Str("duration".into()), false),
        ] {
            let (mut g, image) = static_atl_graph();
            let atl = g.field(image, "atl").context("ATL")?;
            let statement = g.seq(g.field(atl, "statements").context("statements")?)[0];
            let key = add(&mut g, Value::Str("duration".into()));
            let duration = add(&mut g, duration);
            let state = g.state(statement).context("state")?;
            let Value::Dict(fields) = &mut g.values[state] else { anyhow::bail!("state dictionary") };
            fields.push((key, duration));
            assert_eq!(image_expression(&g, image).is_some(), accepted);
        }
        Ok(())
    }

    #[test]
    fn rejects_atl_animation_fields() -> Result<()> {
        let (mut g, image) = static_atl_graph();
        let atl = g.field(image, "atl").context("image ATL missing")?;
        let animation_key = add(&mut g, Value::Str("animation".into()));
        let animation = add(&mut g, Value::Bool(true));
        let state = g.state(atl).context("ATL state missing")?;
        if let Value::Dict(fields) = &mut g.values[state] {
            fields.push((animation_key, animation));
        } else {
            anyhow::bail!("ATL state is not a dictionary");
        }
        assert_eq!(image_expression(&g, image), None);

        let (mut g, image) = static_atl_graph();
        let atl = g.field(image, "atl").context("image ATL missing")?;
        let statement = *g.seq(g.field(atl, "statements").context("ATL statements missing")?).first().context("ATL statement missing")?;
        let duration_key = add(&mut g, Value::Str("duration".into()));
        let duration = add(&mut g, Value::Int(1));
        let state = g.state(statement).context("multipurpose state missing")?;
        if let Value::Dict(fields) = &mut g.values[state] {
            fields.push((duration_key, duration));
        } else {
            anyhow::bail!("multipurpose state is not a dictionary");
        }
        assert_eq!(image_expression(&g, image), None);

        let (mut g, image) = static_atl_graph();
        let atl = g.field(image, "atl").context("image ATL missing")?;
        let statement = *g.seq(g.field(atl, "statements").context("ATL statements missing")?).first().context("ATL statement missing")?;
        let revolution_key = add(&mut g, Value::Str("revolution".into()));
        let revolution = add(&mut g, Value::Int(1));
        let state = g.state(statement).context("multipurpose state missing")?;
        if let Value::Dict(fields) = &mut g.values[state] {
            fields.push((revolution_key, revolution));
        } else {
            anyhow::bail!("multipurpose state is not a dictionary");
        }
        assert_eq!(image_expression(&g, image), None);
        Ok(())
    }
}
