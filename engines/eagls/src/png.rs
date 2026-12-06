//! PNG 读写（图片导出 / 导入用）：RGBA8。

use anyhow::{Context, Result, ensure};

/// RGBA8 → PNG。
pub fn encode(rgba: &[u8], width: u32, height: u32) -> Result<Vec<u8>> {
    ensure!(rgba.len() == width as usize * height as usize * 4, "{}", tr!("像素数据和尺寸不匹配", "pixel data does not match the size"));
    let mut out = Vec::new();
    let mut enc = png::Encoder::new(&mut out, width, height);
    enc.set_color(png::ColorType::Rgba);
    enc.set_depth(png::BitDepth::Eight);
    let mut w = enc.write_header()?;
    w.write_image_data(rgba)?;
    w.finish()?;
    Ok(out)
}

/// PNG → (RGBA8, 宽, 高)。灰度、调色板、16 位都转成 RGBA8。
pub fn decode(bytes: &[u8]) -> Result<(Vec<u8>, u32, u32)> {
    let mut dec = png::Decoder::new(std::io::Cursor::new(bytes));
    dec.set_transformations(png::Transformations::normalize_to_color8() | png::Transformations::ALPHA);
    let mut reader = dec.read_info().context(tr!("不是 PNG", "not a PNG"))?;
    let mut buf = vec![0; reader.output_buffer_size().context(tr!("PNG 太大", "PNG is too large"))?];
    let info = reader.next_frame(&mut buf)?;
    buf.truncate(info.buffer_size());
    let rgba = match info.color_type {
        png::ColorType::Rgba => buf,
        png::ColorType::Rgb => buf.as_chunks::<3>().0.iter().flat_map(|p| [p[0], p[1], p[2], 255]).collect(),
        png::ColorType::GrayscaleAlpha => buf.as_chunks::<2>().0.iter().flat_map(|p| [p[0], p[0], p[0], p[1]]).collect(),
        png::ColorType::Grayscale => buf.iter().flat_map(|&g| [g, g, g, 255]).collect(),
        png::ColorType::Indexed => anyhow::bail!("{}", tr!("调色板 PNG 没能展开", "indexed PNG was not expanded")),
    };
    Ok((rgba, info.width, info.height))
}

#[cfg(test)]
mod tests {
    #[test]
    fn roundtrip() {
        let rgba: Vec<u8> = (0..24u8).collect();
        let png = super::encode(&rgba, 3, 2).unwrap();
        assert_eq!(super::decode(&png).unwrap(), (rgba, 3, 2));
        assert!(super::decode(b"nope").is_err());
    }
}
