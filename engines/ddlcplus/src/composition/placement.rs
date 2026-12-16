//! Numeric-only evaluation of the game's serialized transform bytecode; no Python execution.
#[cfg(test)]
use super::render::point;
use super::{
    blocks::{array, int, text},
    render::Matrix,
};
use anyhow::{Context, Result, ensure};
use std::collections::BTreeMap;
use vnab_unity::Value;
pub(crate) fn scalar(v: &Value) -> Option<f64> {
    match v {
        Value::Float(n) => Some(*n as f64),
        Value::Double(n) => Some(*n),
        _ => v.as_i64().map(|n| n as f64),
    }
}
pub(crate) fn eval(v: &Value, vars: &BTreeMap<String, f64>) -> Option<f64> {
    let code = array(v, "instructions");
    let strings = array(v, "constantStrings");
    if code.len() == 2
        && int(&code[0], "type") == 7
        && int(&code[1], "type") == 22
        && strings.get(int(&code[0], "argumentIndex") as usize).and_then(Value::as_str) == Some("config")
    {
        return match strings.get(int(&code[1], "argumentIndex") as usize).and_then(Value::as_str) {
            Some("screen_width") => Some(1280.),
            Some("screen_height") => Some(720.),
            _ => None,
        };
    }
    let mut stack = Vec::<f64>::new();
    for instruction in array(v, "instructions") {
        let kind = int(instruction, "type");
        let i = usize::try_from(int(instruction, "argumentIndex")).ok()?;
        match kind {
            1 => stack.push(scalar(array(v, "constantFloats").get(i)?)?),
            7 => stack.push(*vars.get(array(v, "constantStrings").get(i)?.as_str()?)?),
            2 => {
                let n = stack.pop()?;
                stack.push(-n)
            }
            15 => {
                let n = stack.pop()?;
                stack.push(f64::from(n == 0.))
            }
            3..=6 | 9..=14 | 16 | 17 => {
                let b = stack.pop()?;
                let a = stack.pop()?;
                let n = match kind {
                    3 => a + b,
                    4 => a - b,
                    5 => a * b,
                    6 => a / b,
                    9 => f64::from(a == b),
                    10 => f64::from(a != b),
                    11 => f64::from(a > b),
                    12 => f64::from(a >= b),
                    13 => f64::from(a < b),
                    14 => f64::from(a <= b),
                    16 => f64::from(a != 0. && b != 0.),
                    17 => f64::from(a != 0. || b != 0.),
                    _ => return None,
                };
                stack.push(n)
            }
            _ => return None,
        }
    }
    (stack.len() == 1 && stack[0].is_finite()).then(|| stack[0])
}
pub(crate) const NAMES: [&str; 14] =
    ["XZoom", "YZoom", "Alpha", "FixedAlpha", "XPos", "YPos", "XAnchor", "YAnchor", "XTile", "YTile", "XOffset", "YOffset", "Rotate", "Additive"];
#[derive(Debug, Clone)]
pub(crate) struct Placement {
    pub values: [f64; 14],
    pub mask: u16,
}
impl Default for Placement {
    fn default() -> Self {
        Self { values: [1., 1., 1., 1., 0.5, 1., 0.5, 1., 0.5, 0.5, 0., 0., 0., 0.], mask: 0 }
    }
}
impl Placement {
    pub fn tiled(&self, source: &super::render::Plan) -> Result<super::render::Plan> {
        let nx = self.values[8].max(1.).round_ties_even() as u32;
        let ny = self.values[9].max(1.).round_ties_even() as u32;
        ensure!(nx <= 16 && ny <= 16 && nx * ny <= 64, "tiling count exceeds limit");
        if nx == 1 && ny == 1 {
            return Ok(source.clone());
        }
        let size = [source.size[0].checked_mul(nx).context("tile width overflow")?, source.size[1].checked_mul(ny).context("tile height overflow")?];
        ensure!(size.iter().all(|&n| n <= 8192), "tile canvas exceeds limit");
        let mut parts = Vec::new();
        for x in 0..nx {
            for y in 0..ny {
                for p in &source.parts {
                    let mut p = p.clone();
                    p.matrix = super::render::mul([1., 0., 0., 1., (x * source.size[0]) as f64, (y * source.size[1]) as f64], p.matrix);
                    parts.push(p)
                }
            }
        }
        Ok(super::render::Plan { size, parts })
    }
    pub fn set(&mut self, index: usize, value: f64) -> Result<()> {
        ensure!(value.is_finite(), "nonfinite transform");
        self.values[index] = value;
        self.mask |= 1 << index;
        Ok(())
    }
    pub fn apply(&mut self, other: &Self) {
        for i in 0..14 {
            if other.mask & (1 << i) != 0 {
                self.values[i] = other.values[i];
                self.mask |= 1 << i
            }
        }
    }
    pub fn data(&mut self, data: &Value, vars: &BTreeMap<String, f64>) -> Result<()> {
        for (i, name) in NAMES.iter().enumerate() {
            if int(data, &format!("Has{name}")) == 0 {
                continue;
            }
            let mut value = if *name == "FixedAlpha" {
                data.get("Applied").and_then(|v| v.get(name)).and_then(scalar)
            } else {
                data.get(&format!("{name}Expr")).and_then(|v| eval(v, vars))
            }
            .with_context(|| format!("unresolved transform {name}"))?;
            // RenpyTransformData.Normalize treats integral |pos|>1 as pixels;
            // fractional values and offsets/anchors are left unchanged.
            if [4, 5].contains(&i) && value.abs() > 1. && value.fract() == 0. {
                value /= if i == 4 { 1280. } else { 720. };
            }
            self.set(i, value)?;
        }
        Ok(())
    }
    pub fn matrix(&self, size: [u32; 2], screen: [u32; 2]) -> Result<Matrix> {
        let v = &self.values;
        ensure!(v[13] == 0., "additive runtime image requires its material renderer");
        let (sin, cos) = v[12].to_radians().sin_cos();
        let (a, b, c, d) = (cos * v[0], sin * v[0], -sin * v[1], cos * v[1]);
        let (w, h) = (size[0] as f64, size[1] as f64);
        let cx = screen[0] as f64 * v[4] + (0.5 - v[6]) * w * v[0] + v[10];
        let cy = screen[1] as f64 * v[5] + (0.5 - v[7]) * h * v[1] + v[11];
        Ok([a, b, c, d, cx - a * w / 2. - c * h / 2., cy - b * w / 2. - d * h / 2.])
    }
    pub fn alpha(&self) -> f64 {
        (self.values[2] * self.values[3]).clamp(0., 1.)
    }
}
pub(crate) fn bindings(block: &Value, args: &[Value], outer: &BTreeMap<String, f64>) -> BTreeMap<String, f64> {
    let parameters = array(block, "callParameters");
    let mut vars = outer.clone();
    for p in parameters {
        if let Some(n) = p.get("expression").and_then(|e| eval(e, &vars)) {
            vars.insert(text(p, "name").to_owned(), n);
        }
    }
    for (i, arg) in args.iter().enumerate() {
        let name = if int(arg, "hasPairValue") != 0 { text(arg, "name") } else { parameters.get(i).map(|p| text(p, "name")).unwrap_or_default() };
        if let Some(n) = arg.get("expression").and_then(|e| eval(e, &vars)) {
            vars.insert(name.to_owned(), n);
        }
    }
    vars
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn bottom_anchor_matches_runtime() {
        let p = Placement::default();
        let m = p.matrix([960, 960], [1280, 720]).unwrap();
        assert_eq!(point(m, 0., 0.), [160., -240.]);
        assert_eq!(point(m, 960., 960.), [1120., 720.]);
    }
    #[test]
    fn updating_one_transform_preserves_other_fields() {
        let mut a = Placement::default();
        a.set(4, 0.25).unwrap();
        let mut b = Placement::default();
        b.set(2, 0.5).unwrap();
        a.apply(&b);
        assert_eq!(a.values[4], 0.25);
        assert_eq!(a.alpha(), 0.5);
    }
}
