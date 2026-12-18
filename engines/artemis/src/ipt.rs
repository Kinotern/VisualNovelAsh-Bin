//! Bounded reader for Artemis IPT image composition tables. This parses only
//! literal table syntax; no Lua code is evaluated.
use anyhow::{Context, Result, ensure};
use vnab_core::{Task, browse::Frame};

const MAX_INPUT: usize = 1 << 20;
const MAX_ITEMS: usize = 256;
const MAX_PIXELS: u64 = 64 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq)]
enum Value {
    Str(String),
    Num(i64),
    Table(Vec<(Option<String>, Value)>),
}

struct Parser<'a> {
    s: &'a [u8],
    p: usize,
    depth: usize,
    items: usize,
}
impl<'a> Parser<'a> {
    fn ws(&mut self) {
        loop {
            while self.p < self.s.len() && self.s[self.p].is_ascii_whitespace() {
                self.p += 1;
            }
            if self.s.get(self.p..self.p + 2) == Some(b"--") {
                self.p += 2;
                if self.s.get(self.p..self.p + 2) == Some(b"[[") {
                    self.p += 2;
                    while self.p + 1 < self.s.len() && self.s.get(self.p..self.p + 2) != Some(b"]]") {
                        self.p += 1;
                    }
                    if self.p + 1 < self.s.len() {
                        self.p += 2;
                    } else {
                        self.p = self.s.len();
                    }
                } else {
                    while self.p < self.s.len() && self.s[self.p] != b'\n' {
                        self.p += 1;
                    }
                }
                continue;
            }
            break;
        }
    }
    fn byte(&mut self, b: u8) -> Result<()> {
        self.ws();
        ensure!(self.s.get(self.p) == Some(&b), "IPT syntax error at {}", self.p);
        self.p += 1;
        Ok(())
    }
    fn ident(&mut self) -> Result<String> {
        self.ws();
        let a = self.p;
        while self.p < self.s.len() && (self.s[self.p].is_ascii_alphanumeric() || self.s[self.p] == b'_') {
            self.p += 1;
        }
        ensure!(self.p > a, "expected identifier");
        Ok(String::from_utf8(self.s[a..self.p].to_vec())?)
    }
    fn value(&mut self) -> Result<Value> {
        self.ws();
        self.items += 1;
        ensure!(self.items <= MAX_ITEMS, "too many IPT values");
        match *self.s.get(self.p).context("missing IPT value")? {
            b'{' => self.table(),
            b'"' | b'\'' => {
                let q = self.s[self.p];
                self.p += 1;
                let mut v = Vec::new();
                while self.p < self.s.len() && self.s[self.p] != q {
                    ensure!(self.s[self.p] != b'\\', "escaped strings are unsupported");
                    v.push(self.s[self.p]);
                    self.p += 1;
                    ensure!(v.len() <= 4096, "IPT string too long");
                }
                ensure!(self.p < self.s.len(), "unterminated string");
                self.p += 1;
                Ok(Value::Str(String::from_utf8(v)?))
            }
            b'-' | b'0'..=b'9' => {
                let a = self.p;
                if self.s[self.p] == b'-' {
                    self.p += 1;
                }
                while self.p < self.s.len() && self.s[self.p].is_ascii_digit() {
                    self.p += 1;
                }
                Ok(Value::Num(std::str::from_utf8(&self.s[a..self.p])?.parse()?))
            }
            _ => anyhow::bail!("unsupported IPT expression"),
        }
    }
    fn table(&mut self) -> Result<Value> {
        self.depth += 1;
        ensure!(self.depth <= 8, "IPT nesting too deep");
        self.byte(b'{')?;
        let mut v = Vec::new();
        loop {
            self.ws();
            if self.s.get(self.p) == Some(&b'}') {
                self.p += 1;
                break;
            }
            ensure!(v.len() < MAX_ITEMS, "too many IPT entries");
            let save = self.p;
            let key = if self.s.get(self.p).is_some_and(|b| b.is_ascii_alphabetic() || *b == b'_') {
                let k = self.ident()?;
                self.ws();
                if self.s.get(self.p) == Some(&b'=') {
                    self.p += 1;
                    Some(k)
                } else {
                    self.p = save;
                    None
                }
            } else {
                None
            };
            let val = self.value()?;
            v.push((key, val));
            self.ws();
            if self.s.get(self.p) == Some(&b',') {
                self.p += 1;
            } else if self.s.get(self.p) != Some(&b'}') {
                anyhow::bail!("expected comma or brace");
            }
        }
        self.depth -= 1;
        Ok(Value::Table(v))
    }
}
fn field<'a>(v: &'a Value, k: &str) -> Option<&'a Value> {
    if let Value::Table(t) = v { t.iter().find(|(key, _)| key.as_deref() == Some(k)).map(|(_, v)| v) } else { None }
}
fn num(v: &Value, k: &str) -> Result<u32> {
    let Value::Num(n) = field(v, k).with_context(|| format!("missing {k}"))? else { anyhow::bail!("{k} must be integer") };
    ensure!(*n >= 0 && *n <= 32768, "invalid {k}");
    Ok(*n as u32)
}
fn coord(v: &Value, k: &str) -> Result<i32> {
    let Value::Num(n) = field(v, k).with_context(|| format!("missing {k}"))? else { anyhow::bail!("{k} must be integer") };
    ensure!((-32768..=32768).contains(n), "invalid {k}");
    Ok(*n as i32)
}
fn check_frame(f: &Frame) -> Result<()> {
    ensure!(f.channels == 4, "IPT images must be RGBA");
    ensure!(f.width > 0 && f.height > 0 && u64::from(f.width) * u64::from(f.height) <= MAX_PIXELS, "invalid image dimensions");
    ensure!(f.pixels.len() == f.width as usize * f.height as usize * 4, "invalid image buffer");
    Ok(())
}
fn string<'a>(v: &'a Value, k: &str) -> Result<&'a str> {
    let Value::Str(s) = field(v, k).with_context(|| format!("missing {k}"))? else { anyhow::bail!("{k} must be string") };
    Ok(s)
}
fn blit(dst: &mut Frame, src: &Frame, x: i32, y: i32) {
    for sy in 0..src.height {
        for sx in 0..src.width {
            let dx = x + sx as i32;
            let dy = y + sy as i32;
            if dx < 0 || dy < 0 || dx >= dst.width as i32 || dy >= dst.height as i32 {
                continue;
            }
            let a = ((sy * src.width + sx) * 4) as usize;
            let b = ((dy as u32 * dst.width + dx as u32) * 4) as usize;
            let sa = u32::from(src.pixels[a + 3]);
            let da = u32::from(dst.pixels[b + 3]);
            let inv = 255 - sa;
            let alpha = sa * 255 + da * inv;
            for c in 0..3 {
                dst.pixels[b + c] = if alpha == 0 {
                    0
                } else {
                    ((u32::from(src.pixels[a + c]) * sa * 255 + u32::from(dst.pixels[b + c]) * da * inv + alpha / 2) / alpha) as u8
                };
            }
            dst.pixels[b + 3] = ((alpha + 127) / 255) as u8;
        }
    }
}
/// Resolve each declared relative logical filename through the caller catalog.
pub fn render(_name: &str, bytes: &[u8], resolve: &mut dyn FnMut(&str) -> Result<Frame>, task: &Task) -> Result<Vec<Frame>> {
    let root = parse_root(bytes)?;
    let mode = string(&root, "mode")?;
    let base = field(&root, "base").context("missing base")?;
    let (bw, bh) = (num(base, "w")?, num(base, "h")?);
    ensure!(bw > 0 && bh > 0 && u64::from(bw) * u64::from(bh) <= MAX_PIXELS, "invalid IPT canvas size");
    let mut canvas = Frame { width: bw, height: bh, channels: 4, pixels: vec![0; (bw as usize) * (bh as usize) * 4], delay_ms: 0 };
    if mode == "diff" {
        let Value::Table(t) = base else { anyhow::bail!("base must be table") };
        let Some((_, Value::Str(file))) = t.first() else { anyhow::bail!("diff base filename missing") };
        canvas = resolve(file)?;
        check_frame(&canvas)?;
        ensure!(canvas.width == bw && canvas.height == bh, "base dimensions mismatch");
    }
    let Value::Table(entries) = &root else { anyhow::bail!("IPT root must be table") };
    let mut frames = Vec::new();
    if mode == "diff" || mode == "cut" {
        for (_, item) in entries {
            if field(item, "file").is_none() {
                continue;
            }
            task.check()?;
            let file = string(item, "file")?;
            let src = resolve(file)?;
            check_frame(&src)?;
            let x = coord(item, "x")?;
            let y = coord(item, "y")?;
            blit(&mut canvas, &src, x, y);
        }
        frames.push(canvas);
    } else if mode == "anime_full" {
        let delay = num(base, "time")?;
        ensure!(delay > 0 && delay <= 60000, "invalid animation time");
        let mut total = 0usize;
        for (_, item) in entries {
            if let Value::Table(t) = item {
                if let Some((_, Value::Str(file))) = t.first() {
                    task.check()?;
                    let mut f = resolve(file)?;
                    check_frame(&f)?;
                    total = total.checked_add(f.pixels.len()).context("animation size overflow")?;
                    ensure!(total <= 256 << 20, "animation exceeds memory limit");
                    f.delay_ms = delay;
                    frames.push(f);
                }
            }
        }
        ensure!(!frames.is_empty(), "empty anime_full");
    } else {
        anyhow::bail!("unsupported IPT mode: {mode}");
    }
    Ok(frames)
}

fn parse_root(bytes: &[u8]) -> Result<Value> {
    ensure!(bytes.len() <= MAX_INPUT, "IPT exceeds input limit");
    let text = std::str::from_utf8(bytes)?.trim_start_matches('\u{feff}');
    let mut p = Parser { s: text.as_bytes(), p: 0, depth: 0, items: 0 };
    ensure!(p.ident()? == "ipt", "not an image IPT declaration");
    p.byte(b'=')?;
    let root = p.value()?;
    p.ws();
    ensure!(p.p == p.s.len(), "trailing IPT code rejected");
    Ok(root)
}

/// Return true only for recognized image composition IPT tables.
pub fn is_image(bytes: &[u8]) -> bool {
    parse_root(bytes).ok().and_then(|v| string(&v, "mode").ok().map(str::to_owned)).is_some_and(|m| matches!(m.as_str(), "diff" | "cut" | "anime_full"))
}

#[cfg(test)]
mod tests {
    use super::*;
    fn frame(w: u32, h: u32, p: [u8; 4]) -> Frame {
        Frame { width: w, height: h, channels: 4, pixels: p.repeat((w * h) as usize), delay_ms: 0 }
    }
    fn render_text(s: &str, map: &[(&str, Frame)]) -> Result<Vec<Frame>> {
        render("x", s.as_bytes(), &mut |n| map.iter().find(|(k, _)| *k == n).map(|(_, v)| v.clone()).context("missing fixture"), &Task::silent())
    }
    #[test]
    fn diff_calls_are_isolated_and_alpha_composites() {
        let base = frame(1, 1, [0, 0, 255, 255]);
        let overlay = frame(1, 1, [255, 0, 0, 128]);
        let s = "ipt={mode='diff',base={'bg',w=1,h=1}, {file='o',x=0,y=0}}";
        let a = render_text(s, &[("bg", base.clone()), ("o", overlay.clone())]).unwrap();
        let b = render_text(s, &[("bg", base), ("o", overlay)]).unwrap();
        assert_eq!(a[0].pixels, b[0].pixels);
        assert_eq!(&a[0].pixels[..], [128, 0, 127, 255]);
    }
    #[test]
    fn cut_uses_declared_coordinates() {
        let s = "ipt={mode='cut',base={w=3,h=2}, {file='p',x=1,y=1}}";
        let out = render_text(s, &[("p", frame(1, 1, [1, 2, 3, 255]))]).unwrap();
        assert_eq!(&out[0].pixels[16..20], [1, 2, 3, 255]);
    }
    #[test]
    fn rejects_code_and_bad_frame() {
        assert!(render_text("graph_ipt={mode='diff'}", &[]).is_err());
        assert!(render_text("ipt={mode='diff',base={'bg',w=1,h=1}}; os.execute('bad')", &[("bg", frame(1, 1, [0; 4]))]).is_err());
        let bad = Frame { channels: 3, ..frame(1, 1, [0; 4]) };
        assert!(render_text("ipt={mode='cut',base={w=1,h=1},{file='p',x=0,y=0}}", &[("p", bad)]).is_err());
    }
}
