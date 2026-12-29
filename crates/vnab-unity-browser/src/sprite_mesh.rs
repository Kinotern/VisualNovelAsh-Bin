//! Clip tightly packed sprites by their serialized mesh before compositing.
use anyhow::{Context, Result, ensure};
use vnab_core::browse::Frame;
use vnab_unity::Value;
fn arr(v: &Value) -> &[Value] {
    if let Value::Arr(v) = v { v } else { &[] }
}
fn num(v: &Value, key: &str) -> Result<usize> {
    usize::try_from(v.get(key).and_then(Value::as_i64).context("Sprite mesh number missing")?).map_err(Into::into)
}
fn real(v: &Value, key: &str) -> Result<f64> {
    let n = match v.get(key) {
        Some(Value::Float(v)) => *v as f64,
        Some(Value::Double(v)) => *v,
        _ => anyhow::bail!("Sprite mesh scalar missing {key}"),
    };
    ensure!(n.is_finite(), "Sprite mesh nonfinite scalar");
    Ok(n)
}
fn bytes(v: &Value) -> Result<Vec<u8>> {
    if let Some(b) = v.as_bytes() {
        return Ok(b.to_vec());
    }
    arr(v).iter().map(|v| u8::try_from(v.as_i64().context("Sprite mesh byte missing")?).map_err(Into::into)).collect()
}
fn edge(a: [f64; 2], b: [f64; 2], p: [f64; 2]) -> f64 {
    (b[0] - a[0]) * (p[1] - a[1]) - (b[1] - a[1]) * (p[0] - a[0])
}
pub(crate) fn clip(mut frame: Frame, sprite: &Value) -> Result<Frame> {
    let Some(rd) = sprite.get("m_RD") else { return Ok(frame) };
    let Some(vd) = rd.get("m_VertexData") else { return Ok(frame) };
    let count = num(vd, "m_VertexCount")?;
    if count == 0 {
        return Ok(frame);
    }
    ensure!(count <= 65535, "Sprite mesh vertex count too large");
    let channels = arr(vd.get("m_Channels").context("Sprite mesh channels missing")?);
    let position = channels.first().context("Sprite mesh position channel missing")?;
    ensure!(num(position, "format")? == 0 && num(position, "dimension")? & 15 >= 2, "unsupported Sprite mesh position format");
    let stream = num(position, "stream")?;
    ensure!(stream < 16, "Sprite mesh stream count too large");
    let mut strides = [0usize; 16];
    for ch in channels {
        let dim = num(ch, "dimension")? & 15;
        if dim == 0 {
            continue;
        }
        let s = num(ch, "stream")?;
        ensure!(s < 16, "invalid Sprite vertex stream");
        let size = match num(ch, "format")? {
            0 | 10 | 11 => 4,
            1 | 4 | 5 | 8 | 9 => 2,
            2 | 3 | 6 | 7 => 1,
            _ => anyhow::bail!("unknown Sprite channel format"),
        };
        strides[s] = strides[s].max(num(ch, "offset")? + dim * size);
    }
    let mut start = 0;
    for stride in strides.iter().take(stream) {
        start = (start + stride * count + 15) & !15
    }
    let raw = bytes(vd.get("m_DataSize").context("Sprite vertex data missing")?)?;
    let offset = num(position, "offset")?;
    let pivot = sprite.get("m_Pivot").context("Sprite pivot missing")?;
    let units = real(sprite, "m_PixelsToUnits")?;
    let px = real(pivot, "x")? * frame.width as f64;
    let py = (1. - real(pivot, "y")?) * frame.height as f64;
    let mut points = Vec::with_capacity(count);
    for i in 0..count {
        let at = start + i * strides[stream] + offset;
        let p = raw.get(at..at + 8).context("Sprite mesh position out of bounds")?;
        let x = f32::from_le_bytes(p[..4].try_into()?) as f64 * units + px;
        let y = py - f32::from_le_bytes(p[4..].try_into()?) as f64 * units;
        ensure!(x.is_finite() && y.is_finite(), "nonfinite Sprite vertex");
        points.push([x, y]);
    }
    let indices = bytes(rd.get("m_IndexBuffer").context("Sprite mesh indices missing")?)?;
    let mut triangles = Vec::new();
    for sub in arr(rd.get("m_SubMeshes").context("Sprite submeshes missing")?) {
        ensure!(num(sub, "topology")? == 0, "unsupported Sprite mesh topology");
        let first = num(sub, "firstByte")?;
        let n = num(sub, "indexCount")?;
        let base = num(sub, "baseVertex")?;
        ensure!(n % 3 == 0 && n <= 1_000_000, "invalid Sprite triangle count");
        let data = indices.get(first..first.checked_add(n * 2).context("Sprite index overflow")?).context("Sprite indices out of bounds")?;
        for tri in data.as_chunks::<6>().0 {
            let mut p = [[0.; 2]; 3];
            for j in 0..3 {
                let i = u16::from_le_bytes(tri[j * 2..j * 2 + 2].try_into()?) as usize + base;
                p[j] = *points.get(i).context("Sprite vertex index out of bounds")?
            }
            triangles.push(p);
        }
    }
    ensure!(!triangles.is_empty(), "Sprite mesh has no triangles");
    let (w, h) = (frame.width as usize, frame.height as usize);
    // Two triangles covering all four canvas corners need no per-pixel mask.
    // Check the union and shared diagonal, rather than only the bounding box.
    if triangles.len() == 2 {
        let corner = |p: [f64; 2]| -> Option<u8> {
            let x = if p[0].abs() < 1e-5 {
                0
            } else if (p[0] - w as f64).abs() < 1e-5 {
                1
            } else {
                return None;
            };
            let y = if p[1].abs() < 1e-5 {
                0
            } else if (p[1] - h as f64).abs() < 1e-5 {
                2
            } else {
                return None;
            };
            Some(x | y)
        };
        let masks = triangles.iter().map(|tri| tri.iter().try_fold(0u8, |mask, &p| Some(mask | (1 << corner(p)?)))).collect::<Option<Vec<_>>>();
        if let Some(m) = masks {
            let shared = m[0] & m[1];
            if m.iter().all(|m| m.count_ones() == 3) && m[0] | m[1] == 15 && (shared == 0b1001 || shared == 0b0110) {
                return Ok(frame);
            }
        }
    }
    let mut coverage = vec![0u8; w * h];
    for tri in triangles {
        let area = edge(tri[0], tri[1], tri[2]);
        if area.abs() < 1e-8 {
            continue;
        }
        let sign = area.signum();
        let left = tri.iter().map(|p| p[0]).fold(f64::INFINITY, f64::min).floor().max(0.) as usize;
        let right = (tri.iter().map(|p| p[0]).fold(f64::NEG_INFINITY, f64::max).ceil().max(0.) as usize).min(w);
        let top = tri.iter().map(|p| p[1]).fold(f64::INFINITY, f64::min).floor().max(0.) as usize;
        let bottom = (tri.iter().map(|p| p[1]).fold(f64::NEG_INFINITY, f64::max).ceil().max(0.) as usize).min(h);
        for y in top..bottom {
            for x in left..right {
                for (i, (sx, sy)) in [(0.25, 0.25), (0.75, 0.25), (0.25, 0.75), (0.75, 0.75)].into_iter().enumerate() {
                    let p = [x as f64 + sx, y as f64 + sy];
                    if (0..3).all(|j| edge(tri[j], tri[(j + 1) % 3], p) * sign >= -1e-7) {
                        coverage[y * w + x] |= 1 << i;
                    }
                }
            }
        }
    }
    for (p, m) in frame.pixels.as_chunks_mut::<4>().0.iter_mut().zip(coverage) {
        p[3] = ((p[3] as u32 * m.count_ones() + 2) / 4) as u8;
        if p[3] == 0 {
            p[..3].fill(0)
        }
    }
    Ok(frame)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn obj(fields: Vec<(&str, Value)>) -> Value {
        Value::Obj(fields.into_iter().map(|(k, v)| (k.into(), v)).collect())
    }
    fn integer(n: i64) -> Value {
        Value::Int(n)
    }
    fn sprite(indices: &[u16]) -> Value {
        let vertices: [[f32; 3]; 4] = [[0., 4., 0.], [4., 4., 0.], [4., 0., 0.], [0., 0., 0.]];
        let raw: Vec<u8> = vertices.into_iter().flatten().flat_map(f32::to_le_bytes).collect();
        obj(vec![
            ("m_Pivot", obj(vec![("x", Value::Float(0.)), ("y", Value::Float(0.))])),
            ("m_PixelsToUnits", Value::Float(1.)),
            (
                "m_RD",
                obj(vec![
                    (
                        "m_VertexData",
                        obj(vec![
                            ("m_VertexCount", integer(4)),
                            (
                                "m_Channels",
                                Value::Arr(vec![obj(vec![("format", integer(0)), ("dimension", integer(3)), ("stream", integer(0)), ("offset", integer(0))])]),
                            ),
                            ("m_DataSize", Value::Bytes(raw)),
                        ]),
                    ),
                    ("m_IndexBuffer", Value::Bytes(indices.iter().flat_map(|i| i.to_le_bytes()).collect())),
                    (
                        "m_SubMeshes",
                        Value::Arr(vec![obj(vec![
                            ("topology", integer(0)),
                            ("firstByte", integer(0)),
                            ("indexCount", integer(indices.len() as i64)),
                            ("baseVertex", integer(0)),
                        ])]),
                    ),
                ]),
            ),
        ])
    }
    fn frame() -> Frame {
        Frame { width: 4, height: 4, channels: 4, pixels: vec![255; 64], delay_ms: 0 }
    }
    #[test]
    fn triangle_union_has_no_seam_and_excludes_neighbor_pixels() {
        let full = clip(frame(), &sprite(&[0, 1, 2, 0, 2, 3])).unwrap();
        assert!(full.pixels.as_chunks::<4>().0.iter().all(|p| p[3] == 255));
        let half = clip(frame(), &sprite(&[0, 1, 2])).unwrap();
        assert_eq!(half.pixels[(3 * 4) * 4 + 3], 0);
        assert_eq!(half.pixels[(3 * 4 + 3) * 4 + 3], 191);
        assert_eq!(&half.pixels[(3 * 4) * 4..(3 * 4) * 4 + 3], [0, 0, 0]);
    }
    #[test]
    fn invalid_vertex_reference_is_rejected() {
        assert!(clip(frame(), &sprite(&[0, 1, 99])).is_err());
    }
}
