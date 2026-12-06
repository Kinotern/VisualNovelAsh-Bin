//! 帧 ↔ PNG。1 通道写灰度 PNG，3 通道写 RGB，4 通道写 RGBA（文件里是 BGR / BGRA，这里换序）。

use std::path::Path;

use anyhow::{Context, Result, bail};

use super::Frame;

/// PNG 压缩级别：fast 最快（默认），best 文件最小。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Level {
    Fast,
    Best,
}

pub fn encode(f: &Frame, level: Level) -> Result<Vec<u8>> {
    let mut out = Vec::with_capacity(f.pixels.len() / 2);
    {
        let mut enc = png::Encoder::new(&mut out, f.width, f.height);
        enc.set_color(match f.channels {
            1 => png::ColorType::Grayscale,
            3 => png::ColorType::Rgb,
            _ => png::ColorType::Rgba,
        });
        enc.set_depth(png::BitDepth::Eight);
        enc.set_compression(match level {
            Level::Fast => png::Compression::Fast,
            Level::Best => png::Compression::High,
        });
        let mut w = enc.write_header().context(tr!("写 PNG 头失败", "failed to write PNG header"))?;
        let data: Vec<u8> = match f.channels {
            1 => f.pixels.clone(),
            3 => f.pixels.as_chunks::<3>().0.iter().flat_map(|p| [p[2], p[1], p[0]]).collect(),
            _ => f.pixels.as_chunks::<4>().0.iter().flat_map(|p| [p[2], p[1], p[0], p[3]]).collect(),
        };
        w.write_image_data(&data).context(tr!("写 PNG 数据失败", "failed to write PNG data"))?;
    }
    Ok(out)
}

/// 解码 PNG；返回的帧是 BGR / BGRA / 灰度。
pub fn decode(bytes: &[u8]) -> Result<Frame> {
    let mut dec = png::Decoder::new(std::io::Cursor::new(bytes));
    dec.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut reader = dec.read_info().context(tr!("不是有效的 PNG", "not a valid PNG"))?;
    let mut buf = vec![0; reader.output_buffer_size().context(tr!("PNG 尺寸过大", "PNG dimensions too large"))?];
    let info = reader.next_frame(&mut buf).context(tr!("PNG 数据损坏", "PNG data corrupted"))?;
    let (w, h) = (info.width, info.height);
    let src = &buf[..info.buffer_size()];
    let (channels, pixels): (u8, Vec<u8>) = match info.color_type {
        png::ColorType::Grayscale => (1, src.to_vec()),
        png::ColorType::GrayscaleAlpha => (4, src.as_chunks::<2>().0.iter().flat_map(|p| [p[0], p[0], p[0], p[1]]).collect()),
        png::ColorType::Rgb => (3, src.as_chunks::<3>().0.iter().flat_map(|p| [p[2], p[1], p[0]]).collect()),
        png::ColorType::Rgba => (4, src.as_chunks::<4>().0.iter().flat_map(|p| [p[2], p[1], p[0], p[3]]).collect()),
        other => bail!("{}", trf!("不支持的 PNG 颜色类型 {other:?}", "unsupported PNG color type {other:?}")),
    };
    Ok(Frame { width: w, height: h, channels, pixels })
}

pub fn read(path: &Path) -> Result<Frame> {
    decode(&crate::fsx::read(path)?).with_context(|| trf!("读取 {} 失败", "failed to read {}", path.display()))
}

#[cfg(test)]
mod tests {
    #[test]
    fn round_trip() {
        for ch in [1u8, 3, 4] {
            let f = super::Frame { width: 5, height: 3, channels: ch, pixels: (0..15 * u32::from(ch)).map(|i| (i * 7) as u8).collect() };
            assert_eq!(super::decode(&super::encode(&f, super::Level::Fast).unwrap()).unwrap(), f);
        }
    }
}
