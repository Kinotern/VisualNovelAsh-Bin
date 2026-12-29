//! Utage AvatarData: declared category order, one ordinary pattern per tag.
use crate::{
    catalog::{Graphic, array, text},
    dicing::Pointer,
};
use anyhow::{Context, Result, ensure};
use std::collections::BTreeMap;
use std::sync::Arc;
use vnab_core::browse::Frame;
use vnab_unity::Value;
use vnab_unity_browser::{game::quick_name, metadata::SourceMetadata};

#[derive(Debug)]
pub struct Choice {
    pub name: String,
    pub pointer: Pointer,
}
#[derive(Debug)]
pub struct Category {
    pub name: String,
    pub tag: String,
    pub choices: Vec<Choice>,
}
#[derive(Debug)]
pub struct Avatar {
    pub name: String,
    pub size: (u32, u32),
    pub categories: Vec<Category>,
    pub option_tag: String,
}
pub fn pointer(v: &Value) -> Result<Pointer> {
    Ok(Pointer {
        file_id: v.get("m_FileID").and_then(Value::as_i64).context("missing FileID")?,
        path_id: v.get("m_PathID").and_then(Value::as_i64).context("missing PathID")?,
    })
}
pub fn dimension(v: &Value) -> Result<u32> {
    let n = match v {
        Value::Float(n) => f64::from(*n),
        Value::Double(n) => *n,
        _ => v.as_i64().unwrap_or(-1) as f64,
    };
    ensure!(n.is_finite() && n > 0. && n <= 16384., "invalid artwork dimension {n}");
    Ok(n.round() as u32)
}
impl Avatar {
    pub fn parse(value: &Value, meta: &SourceMetadata) -> Result<Self> {
        let size = value.get("size").context("Avatar size missing")?;
        let size = (dimension(size.get("x").context("Avatar width")?)?, dimension(size.get("y").context("Avatar height")?)?);
        ensure!(u64::from(size.0) * u64::from(size.1) <= 64 * 1024 * 1024, "Avatar exceeds 64M pixels");
        let values = value.get("categories").map(array).context("Avatar categories missing")?;
        ensure!(values.len() <= 128, "too many Avatar categories");
        let mut categories = Vec::new();
        for category in values {
            let mut choices = Vec::new();
            for value in category.get("sprites").map(array).unwrap_or(&[]) {
                let reference = pointer(value)?;
                if reference.path_id == 0 {
                    continue;
                }
                ensure!(reference.file_id == 0, "Avatar external Sprite requires explicit dependency resolution");
                let index = meta.ser.objects.iter().position(|o| o.path_id == reference.path_id).context("Avatar Sprite missing")?;
                let prefix = meta.object_prefix(index, 512)?;
                let name = quick_name(&prefix).context("Avatar Sprite name missing")?;
                choices.push(Choice { name, pointer: reference });
            }
            ensure!(choices.len() <= 4096, "too many Avatar choices");
            categories.push(Category { name: text(category, "name").into(), tag: text(category, "tag").into(), choices });
        }
        Ok(Self { name: text(value, "m_Name").into(), size, categories, option_tag: text(value, "optionTag").into() })
    }
    pub fn defaults(&self, graphic: Option<&Graphic>) -> Vec<Option<usize>> {
        self.categories
            .iter()
            .map(|category| {
                if let Some(g) = graphic {
                    let p = g.tags.iter().find(|(k, _)| k.eq_ignore_ascii_case(&category.tag)).map(|(_, v)| v.as_str()).unwrap_or("");
                    category.choices.iter().position(|c| pattern(&c.name) == p || c.name == p || c.name == pattern(p))
                } else if category.tag == self.option_tag {
                    None
                } else {
                    (!category.choices.is_empty()).then_some(0)
                }
            })
            .collect()
    }
    pub fn selected(&self, defaults: &[Option<usize>], facets: &BTreeMap<String, String>) -> Vec<Option<usize>> {
        self.categories
            .iter()
            .enumerate()
            .map(|(i, c)| match facets.get(&format!("tag_{i}")).map(|v| v.as_str()) {
                Some("none") => None,
                Some(value) => value.parse::<usize>().ok().filter(|&n| n < c.choices.len()),
                None => defaults.get(i).copied().flatten(),
            })
            .collect()
    }
    pub fn compose(&self, selection: &[Option<usize>], mut load: impl FnMut(Pointer) -> Result<Arc<Frame>>) -> Result<Frame> {
        ensure!(selection.len() == self.categories.len(), "Avatar selection count mismatch");
        let mut canvas =
            Frame { width: self.size.0, height: self.size.1, channels: 4, pixels: vec![0; self.size.0 as usize * self.size.1 as usize * 4], delay_ms: 0 };
        let mut layers = 0;
        for (category, selected) in self.categories.iter().zip(selection) {
            let Some(index) = selected else { continue };
            let choice = category.choices.get(*index).context("Avatar choice out of bounds")?;
            if category.tag == self.option_tag {
                for part in category.choices.iter().filter(|c| pattern(&c.name) == pattern(&choice.name)) {
                    over_centered(&mut canvas, load(part.pointer)?.as_ref())?;
                    layers += 1;
                }
            } else {
                over_centered(&mut canvas, load(choice.pointer)?.as_ref())?;
                layers += 1;
            }
        }
        ensure!(layers > 0, "当前图样未选择任何可见部件");
        Ok(canvas)
    }
}
fn pattern(s: &str) -> &str {
    s.split('_').next().unwrap_or(s)
}
fn over_centered(dst: &mut Frame, src: &Frame) -> Result<()> {
    dst.check()?;
    src.check()?;
    ensure!(dst.channels == 4 && src.channels == 4, "Avatar requires RGBA");
    let x = (i64::from(dst.width) - i64::from(src.width)) / 2;
    let y = (i64::from(dst.height) - i64::from(src.height)) / 2;
    for row in 0..i64::from(src.height) {
        let dy = y + row;
        if dy < 0 || dy >= i64::from(dst.height) {
            continue;
        }
        for col in 0..i64::from(src.width) {
            let dx = x + col;
            if dx < 0 || dx >= i64::from(dst.width) {
                continue;
            }
            let a = (row as usize * src.width as usize + col as usize) * 4;
            let b = (dy as usize * dst.width as usize + dx as usize) * 4;
            let sa = u32::from(src.pixels[a + 3]);
            if sa == 0 {
                continue;
            }
            if sa == 255 {
                dst.pixels[b..b + 4].copy_from_slice(&src.pixels[a..a + 4]);
                continue;
            }
            let da = u32::from(dst.pixels[b + 3]);
            let inv = 255 - sa;
            let alpha = sa * 255 + da * inv;
            for k in 0..3 {
                dst.pixels[b + k] = ((u32::from(src.pixels[a + k]) * sa * 255 + u32::from(dst.pixels[b + k]) * da * inv + alpha / 2) / alpha) as u8;
            }
            dst.pixels[b + 3] = ((alpha + 127) / 255) as u8;
        }
    }
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn ordinary_parts_are_mutually_exclusive_and_category_order_is_preserved() -> Result<()> {
        let ptr = |id| Pointer { file_id: 0, path_id: id };
        let a = Avatar {
            name: "test".into(),
            size: (1, 1),
            option_tag: "accessory".into(),
            categories: vec![
                Category { name: "Body".into(), tag: "body".into(), choices: vec![Choice { name: "body".into(), pointer: ptr(0) }] },
                Category {
                    name: "Expression".into(),
                    tag: "img".into(),
                    choices: vec![Choice { name: "faceA".into(), pointer: ptr(1) }, Choice { name: "faceB".into(), pointer: ptr(2) }],
                },
            ],
        };
        let mut loaded = Vec::new();
        let frame = a.compose(&[Some(0), Some(1)], |p| {
            loaded.push(p.path_id);
            Ok(Arc::new(Frame { width: 1, height: 1, channels: 4, pixels: vec![p.path_id as u8, 0, 0, 255], delay_ms: 0 }))
        })?;
        assert_eq!(loaded, [0, 2]);
        assert_eq!(frame.pixels, [2, 0, 0, 255]);
        Ok(())
    }
}
