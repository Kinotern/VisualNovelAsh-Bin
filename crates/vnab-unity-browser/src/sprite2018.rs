//! Unity 2018.4 Sprite layout; field order cross-checked against AssetStudio Sprite/VertexData.
use anyhow::{Context, Result, ensure};
use vnab_unity::Value;
struct Reader<'a> {
    data: &'a [u8],
    at: usize,
}
impl Reader<'_> {
    fn skip(&mut self, n: usize) -> Result<()> {
        self.at = self.at.checked_add(n).context("Sprite offset overflow")?;
        ensure!(self.at <= self.data.len(), "truncated Sprite");
        Ok(())
    }
    fn u32(&mut self) -> Result<u32> {
        let n = u32::from_le_bytes(self.data.get(self.at..self.at + 4).context("Sprite u32 truncated")?.try_into()?);
        self.skip(4)?;
        Ok(n)
    }
    fn align(&mut self) -> Result<()> {
        self.skip((4 - self.at % 4) % 4)
    }
    fn count(&mut self, stride: usize) -> Result<usize> {
        let n = self.u32()? as usize;
        ensure!(n <= self.data.len() / stride.max(1), "Sprite array count invalid");
        Ok(n)
    }
    fn array(&mut self, stride: usize) -> Result<()> {
        let n = self.count(stride)?;
        self.skip(n * stride)
    }
    fn string(&mut self) -> Result<String> {
        let n = self.count(1)?;
        let text = std::str::from_utf8(self.data.get(self.at..self.at + n).context("Sprite string truncated")?)?.to_owned();
        self.skip(n)?;
        self.align()?;
        Ok(text)
    }
    fn ptr(&mut self) -> Result<Value> {
        let file = self.u32()? as i32;
        let id = i64::from_le_bytes(self.data.get(self.at..self.at + 8).context("Sprite pointer truncated")?.try_into()?);
        self.skip(8)?;
        Ok(obj(vec![("m_FileID", Value::Int(file as i64)), ("m_PathID", Value::Int(id))]))
    }
    fn rect(&mut self) -> Result<Value> {
        let mut v = vec![];
        for key in ["x", "y", "width", "height"] {
            let n = f32::from_bits(self.u32()?);
            ensure!(n.is_finite(), "Sprite rect nonfinite");
            v.push((key, Value::Float(n)));
        }
        Ok(obj(v))
    }
}
fn obj(fields: Vec<(&str, Value)>) -> Value {
    Value::Obj(fields.into_iter().map(|(k, v)| (k.into(), v)).collect())
}
pub(crate) fn parse(raw: &[u8]) -> Result<Value> {
    let mut r = Reader { data: raw, at: 0 };
    let name = r.string()?;
    let rect = r.rect()?;
    r.skip(8 + 16 + 4 + 8 + 4 + 1)?;
    r.align()?;
    r.skip(24)?;
    let tags = r.count(4)?;
    for _ in 0..tags {
        r.string()?;
    }
    let atlas = r.ptr()?;
    let texture = r.ptr()?;
    r.ptr()?;
    r.array(48)?;
    r.array(1)?;
    r.align()?;
    r.u32()?;
    r.array(4)?;
    r.array(1)?;
    r.align()?;
    r.array(64)?;
    let texture_rect = r.rect()?;
    r.skip(16)?;
    let settings = r.u32()?;
    r.skip(20)?;
    Ok(obj(vec![
        ("m_Name", Value::Str(name)),
        ("m_Rect", rect),
        ("m_SpriteAtlas", atlas),
        ("m_RD", obj(vec![("texture", texture), ("textureRect", texture_rect), ("settingsRaw", Value::UInt(settings as u64))])),
    ]))
}
#[cfg(test)]
mod tests {
    #[test]
    fn rejects_truncated() {
        assert!(super::parse(&[0; 4]).is_err());
    }
}
