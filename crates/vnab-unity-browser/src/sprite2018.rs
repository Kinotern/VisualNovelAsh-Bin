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
    fn bytes(&mut self, n: usize) -> Result<Vec<u8>> {
        let end = self.at.checked_add(n).context("Sprite byte range overflow")?;
        let data = self.data.get(self.at..end).context("Sprite byte range truncated")?.to_vec();
        self.skip(n)?;
        Ok(data)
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
    r.skip(8 + 16)?;
    let pixels_to_units = f32::from_bits(r.u32()?);
    let pivot_x = f32::from_bits(r.u32()?);
    let pivot_y = f32::from_bits(r.u32()?);
    ensure!(pixels_to_units.is_finite() && pixels_to_units > 0. && pivot_x.is_finite() && pivot_y.is_finite(), "invalid Sprite geometry");
    r.skip(4 + 1)?;
    r.align()?;
    r.skip(24)?;
    let tags = r.count(4)?;
    for _ in 0..tags {
        r.string()?;
    }
    let atlas = r.ptr()?;
    let texture = r.ptr()?;
    r.ptr()?;
    let sub_count = r.count(48)?;
    let mut meshes = Vec::new();
    for _ in 0..sub_count {
        let mut fields = Vec::new();
        for name in ["firstByte", "indexCount", "topology", "baseVertex", "firstVertex", "vertexCount"] {
            fields.push((name, Value::UInt(u64::from(r.u32()?))));
        }
        r.skip(24)?;
        meshes.push(obj(fields));
    }
    let n = r.count(1)?;
    let indices = r.bytes(n)?;
    r.align()?;
    let vertex_count = r.u32()?;
    let n = r.count(4)?;
    let mut channels = Vec::new();
    for _ in 0..n {
        let bytes = r.bytes(4)?;
        channels.push(obj(["stream", "offset", "format", "dimension"].into_iter().zip(bytes).map(|(k, v)| (k, Value::UInt(u64::from(v)))).collect()));
    }
    let n = r.count(1)?;
    let vertices = r.bytes(n)?;
    r.align()?;
    r.array(64)?;
    let texture_rect = r.rect()?;
    let offset_x = f32::from_bits(r.u32()?);
    let offset_y = f32::from_bits(r.u32()?);
    r.skip(8)?;
    let settings = r.u32()?;
    r.skip(20)?;
    Ok(obj(vec![
        ("m_Name", Value::Str(name)),
        ("m_Rect", rect),
        ("m_PixelsToUnits", Value::Float(pixels_to_units)),
        ("m_Pivot", obj(vec![("x", Value::Float(pivot_x)), ("y", Value::Float(pivot_y))])),
        ("m_SpriteAtlas", atlas),
        (
            "m_RD",
            obj(vec![
                ("texture", texture),
                ("m_SubMeshes", Value::Arr(meshes)),
                ("m_IndexBuffer", Value::Bytes(indices)),
                (
                    "m_VertexData",
                    obj(vec![
                        ("m_VertexCount", Value::UInt(u64::from(vertex_count))),
                        ("m_Channels", Value::Arr(channels)),
                        ("m_DataSize", Value::Bytes(vertices)),
                    ]),
                ),
                ("textureRect", texture_rect),
                ("textureRectOffset", obj(vec![("x", Value::Float(offset_x)), ("y", Value::Float(offset_y))])),
                ("settingsRaw", Value::UInt(settings as u64)),
            ]),
        ),
    ]))
}
#[cfg(test)]
mod tests {
    #[test]
    fn rejects_truncated() {
        assert!(super::parse(&[0; 4]).is_err());
        let mut r = super::Reader { data: &[1; 8], at: 7 };
        assert!(r.bytes(2).is_err());
        assert_eq!(r.at, 7);
    }
}
