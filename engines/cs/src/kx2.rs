//! KX2：画面变形用的三角形网格（`kx2.int/raster_*.kx2`）。
//!
//! ```text
//! 0x00 "KX2\0"
//! 0x04 f32 x 最小   0x08 f32 y 最小   0x0C f32 x 最大   0x10 f32 y 最大
//! 0x14 u32 三角形数
//! 0x18 起：三角形数 × 3 个顶点 × { f32 x, f32 y, f32 z, u32 颜色 }（每个三角形 48 字节）
//! ```
//! cs2.exe 0x4CC44B 检查签名，0x4CC4D0 读三角形数，每个顶点前三个字段按浮点、第四个按整数搬运。
//! 实测网格 z 均为 0、颜色为 0xFFFFFFFF，头部范围等于全部顶点 x / y 的最小最大值。

use std::fmt::Write as _;

use anyhow::{Context, Result, ensure};
use toml::{Table, Value};

use crate::io::{Reader, Writer};

const MAGIC: &[u8; 4] = b"KX2\0";

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Vertex {
    pub x: f32,
    pub y: f32,
    pub z: f32,
    pub color: u32,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Kx2 {
    /// x 最小、y 最小、x 最大、y 最大。
    pub bounds: [f32; 4],
    pub triangles: Vec<[Vertex; 3]>,
}

pub fn is_kx2(bytes: &[u8]) -> bool {
    bytes.starts_with(MAGIC)
}

/// 写出能精确读回同一个 f32 的小数（TOML 按 f64 读，再转 f32）。
fn float(v: f32) -> String {
    let short = format!("{v:?}");
    if short.parse::<f64>().is_ok_and(|d| d as f32 == v) { short } else { format!("{:?}", f64::from(v)) }
}

fn finite(v: f32) -> Result<f32> {
    ensure!(v.is_finite(), "{}", trf!("坐标 {v} 不是有限数", "coordinate {v} is not finite"));
    Ok(v)
}

impl Kx2 {
    pub fn parse(bytes: &[u8]) -> Result<Self> {
        ensure!(is_kx2(bytes), "{}", tr!("不是 KX2 文件（缺少 KX2 签名）", "not a KX2 file (missing the KX2 signature)"));
        let mut r = Reader::new(bytes);
        r.seek(4)?;
        let f = |r: &mut Reader| -> Result<f32> { finite(f32::from_bits(r.u32()?)) };
        let bounds = [f(&mut r)?, f(&mut r)?, f(&mut r)?, f(&mut r)?];
        let n = r.u32()? as usize;
        ensure!(
            n.checked_mul(48) == Some(r.remaining()),
            "{}",
            trf!("三角形数 {n} 与文件长度 {} 不符", "triangle count {n} does not match the file length {}", bytes.len())
        );
        let mut triangles = Vec::with_capacity(n);
        for _ in 0..n {
            let mut v = || -> Result<Vertex> { Ok(Vertex { x: f(&mut r)?, y: f(&mut r)?, z: f(&mut r)?, color: r.u32()? }) };
            triangles.push([v()?, v()?, v()?]);
        }
        Ok(Self { bounds, triangles })
    }

    pub fn build(&self) -> Result<Vec<u8>> {
        let mut w = Writer::new();
        w.bytes(MAGIC);
        for b in self.bounds {
            w.u32(b.to_bits());
        }
        w.len_u32(self.triangles.len(), tr!("三角形数", "triangle count"))?;
        for v in self.triangles.iter().flatten() {
            for c in [v.x, v.y, v.z] {
                w.u32(c.to_bits());
            }
            w.u32(v.color);
        }
        Ok(w.finish())
    }

    pub fn to_toml(&self, source: &str) -> String {
        let mut out = String::new();
        let _ = writeln!(out, "{}", trf!("#! {source} —— KX2 三角形网格（vnab 导出）", "#! {source} — KX2 triangle mesh (exported by vnab)"));
        let _ = writeln!(
            out,
            "{}",
            tr!(
                "#! triangles 每行一个三角形：三个顶点 [x, y, z, 颜色]。bounds 是 [x 最小, y 最小, x 最大, y 最大]，改顶点后请一并更新。\n",
                "#! triangles: one triangle per line, three vertices [x, y, z, color]. bounds is [x min, y min, x max, y max]; update it after moving vertices.\n"
            )
        );
        let _ = writeln!(out, "[file]\nkind = \"kx2\"  # {}", tr!("文件种类", "file kind"));
        let b = self.bounds.map(float);
        let _ = writeln!(out, "bounds = [{}]", b.join(", "));
        out.push_str("triangles = [\n");
        for t in &self.triangles {
            let vs: Vec<String> = t.iter().map(|v| format!("[{}, {}, {}, 0x{:08X}]", float(v.x), float(v.y), float(v.z), v.color)).collect();
            let _ = writeln!(out, "  [{}],", vs.join(", "));
        }
        out.push_str("]\n");
        out
    }

    pub fn from_toml(src: &str) -> Result<Self> {
        let doc: Table = toml::from_str(src).context(tr!("TOML 语法错误", "TOML syntax error"))?;
        let file = doc.get("file").and_then(Value::as_table).context(tr!("缺少 [file]", "missing [file]"))?;
        let num = |v: &Value| -> Result<f32> {
            let d = v.as_float().or_else(|| v.as_integer().map(|i| i as f64)).with_context(|| trf!("{v} 不是数", "{v} is not a number"))?;
            finite(d as f32)
        };
        let arr = |v: Option<&Value>, n: usize, what: &str| -> Result<Vec<Value>> {
            let a = v
                .and_then(Value::as_array)
                .filter(|a| a.len() == n)
                .with_context(|| tr!(format!("{what} 应为 {n} 项的数组"), format!("{what} should be an array of {n} {}", vnab_core::log::noun(n, "items"))))?;
            Ok(a.clone())
        };
        let b = arr(file.get("bounds"), 4, "bounds")?;
        let bounds = [num(&b[0])?, num(&b[1])?, num(&b[2])?, num(&b[3])?];
        let list = file.get("triangles").and_then(Value::as_array).context(tr!("triangles 应为数组", "triangles should be an array"))?;
        let mut triangles = Vec::with_capacity(list.len());
        for (i, t) in list.iter().enumerate() {
            let what = format!("triangles[{i}]");
            let vs = arr(Some(t), 3, &what)?;
            let mut tri = [Vertex { x: 0.0, y: 0.0, z: 0.0, color: 0 }; 3];
            for (v, out) in vs.iter().zip(&mut tri) {
                let c = arr(Some(v), 4, &what)?;
                let color =
                    c[3].as_integer().and_then(|i| u32::try_from(i).ok()).with_context(|| trf!("{what} 的颜色应为 u32", "{what}: color should be a u32"))?;
                *out = Vertex { x: num(&c[0])?, y: num(&c[1])?, z: num(&c[2])?, color };
            }
            triangles.push(tri);
        }
        Ok(Self { bounds, triangles })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip() {
        let v = |x, y| Vertex { x, y, z: 0.0, color: 0xFFFF_FFFF };
        let k = Kx2 { bounds: [0.0, -0.5, 894.0, 0.1], triangles: vec![[v(0.0, 638.0), v(894.0, 0.1), v(1.0 / 3.0, -0.5)]] };
        let bytes = k.build().unwrap();
        assert_eq!(Kx2::parse(&bytes).unwrap(), k);
        let text = k.to_toml("t.kx2");
        assert_eq!(Kx2::from_toml(&text).unwrap().build().unwrap(), bytes);
        let e = Kx2::from_toml(&text.replace("[0.0, 638.0, 0.0", "[1, 2.5, 0.0")).unwrap();
        assert_eq!((e.triangles[0][0].x, e.triangles[0][0].y), (1.0, 2.5));
    }

    /// 实际样本测试（不在默认测试里跑）。
    #[test]
    #[ignore = "需要样本游戏（VNAB_CS_SAMPLES）"]
    fn real_samples() {
        for name in ["raster_x.kx2", "raster_xw.kx2", "raster_y.kx2", "raster_yw.kx2"] {
            let bytes = crate::samples::member("kx2.int", name);
            let k = Kx2::parse(&bytes).unwrap();
            assert_eq!(k.build().unwrap(), bytes, "{name}");
            let text = k.to_toml(name);
            assert_eq!(Kx2::from_toml(&text).unwrap().build().unwrap(), bytes, "{name}");
            println!("{name}: {} triangles, bounds {:?}\n{}", k.triangles.len(), k.bounds, text.lines().nth(7).unwrap_or(""));
        }
    }
}
