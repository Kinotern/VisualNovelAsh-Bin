//! 轻量通用 Photoshop PSD/PSB 图像解码器（用于独立文件浏览预览，无引擎耦合）。
//!
//! 优先解码 PSD 尾部合成图像（Image Data 段，支持 8/16 位灰度、RGB/RGBA、CMYK，Raw 与 PackBits RLE），
//! 满足任意 PSD 文件的快速预览与缩略图需求。

use anyhow::{Context as _, Result, bail, ensure};
use vnab_core::browse::Frame;

const MAX_DIM_PSD: u32 = 30_000;
const MAX_DIM_PSB: u32 = 300_000;
const MAX_PIXELS: usize = 128 * 1024 * 1024;

fn u16_be(b: &[u8], i: usize) -> Option<u16> {
    Some(u16::from_be_bytes(*b.get(i..)?.first_chunk()?))
}
fn u32_be(b: &[u8], i: usize) -> Option<u32> {
    Some(u32::from_be_bytes(*b.get(i..)?.first_chunk()?))
}
fn u64_be(b: &[u8], i: usize) -> Option<u64> {
    Some(u64::from_be_bytes(*b.get(i..)?.first_chunk()?))
}

fn decode_packbits(src: &[u8], dst: &mut Vec<u8>, expected: usize) -> Result<()> {
    let mut i = 0usize;
    let start_len = dst.len();
    while dst.len() - start_len < expected {
        let &h = src.get(i).context(tr!("PSD PackBits 数据意外截断", "Unexpected EOF in PSD PackBits data"))?;
        i += 1;
        let n = h as i8;
        if n >= 0 {
            let count = usize::from(h) + 1;
            let chunk = src.get(i..i + count).context(tr!("PSD PackBits 字面段越界", "PSD PackBits literal run out of bounds"))?;
            dst.extend_from_slice(chunk);
            i += count;
        } else if n != -128 {
            let count = usize::from((-n) as u8) + 1;
            let &val = src.get(i).context(tr!("PSD PackBits 重复字节越界", "PSD PackBits repeat byte out of bounds"))?;
            i += 1;
            dst.resize(dst.len() + count, val);
        }
    }
    dst.truncate(start_len + expected);
    Ok(())
}

/// 解码 PSD v1 / PSB v2 文件的合成预览图（Image Data 段）为 RGBA8 [`Frame`]。
pub fn decode_composite(bytes: &[u8]) -> Result<Frame> {
    ensure!(bytes.len() >= 26 && bytes.starts_with(b"8BPS"), "{}", tr!("不是有效的 PSD 文件头", "Invalid PSD header"));
    let version = u16_be(bytes, 4).context(tr!("PSD 版本字段截断", "Truncated PSD version field"))?;
    ensure!(matches!(version, 1 | 2), "{}", trf!("不支持的 PSD 版本：{version}", "Unsupported PSD version: {version}"));
    let psb = version == 2;
    let max_dim = if psb { MAX_DIM_PSB } else { MAX_DIM_PSD };
    let channels = usize::from(u16_be(bytes, 12).context(tr!("PSD 通道数字段截断", "Truncated PSD channel count"))?);
    let height = u32_be(bytes, 14).context(tr!("PSD 高度字段截断", "Truncated PSD height"))?;
    let width = u32_be(bytes, 18).context(tr!("PSD 宽度字段截断", "Truncated PSD width"))?;
    let depth = u16_be(bytes, 22).context(tr!("PSD 位深字段截断", "Truncated PSD depth"))?;
    let color_mode = u16_be(bytes, 24).context(tr!("PSD 色彩模式字段截断", "Truncated PSD color mode"))?;

    ensure!(
        width > 0 && height > 0 && width <= max_dim && height <= max_dim,
        "{}",
        trf!("PSD 尺寸非法：{width}×{height}", "Invalid PSD dimensions: {width}×{height}")
    );
    ensure!((1..=56).contains(&channels), "{}", trf!("PSD 通道数非法：{channels}", "Invalid PSD channel count: {channels}"));
    ensure!(matches!(depth, 8 | 16), "{}", trf!("暂不支持 {depth} 位色深的 PSD", "Unsupported PSD bit depth: {depth}"));
    let npix = (width as usize).checked_mul(height as usize).filter(|&n| n <= MAX_PIXELS).context(tr!("PSD 像素规模超限", "PSD pixel count too large"))?;

    let mut pos = 26usize;
    // 1. Color Mode Data
    let cm_len = u32_be(bytes, pos).context(tr!("PSD 色彩模式段截断", "Truncated PSD color mode section"))? as usize;
    pos = pos.checked_add(4 + cm_len).filter(|&p| p <= bytes.len()).context(tr!("PSD 色彩模式段越界", "PSD color mode section out of bounds"))?;
    // 2. Image Resources
    let res_len = u32_be(bytes, pos).context(tr!("PSD 图像资源段截断", "Truncated PSD image resources"))? as usize;
    pos = pos.checked_add(4 + res_len).filter(|&p| p <= bytes.len()).context(tr!("PSD 图像资源段越界", "PSD image resources out of bounds"))?;
    // 3. Layer & Mask Info (4 bytes in PSD, 8 bytes in PSB)
    let lm_len: usize = if psb {
        usize::try_from(u64_be(bytes, pos).context(tr!("PSB 图层段截断", "Truncated PSB layer section"))?).context("PSB layer length overflow")?
    } else {
        u32_be(bytes, pos).context(tr!("PSD 图层段截断", "Truncated PSD layer section"))? as usize
    };
    let lm_hdr = if psb { 8 } else { 4 };
    pos = pos.checked_add(lm_hdr + lm_len).filter(|&p| p <= bytes.len()).context(tr!("PSD 图层段越界", "PSD layer section out of bounds"))?;

    // 4. Image Data (composite)
    let compression = u16_be(bytes, pos).context(tr!("PSD 缺少合成图像数据", "PSD missing composite image data"))?;
    pos += 2;
    let bpc = usize::from(depth / 8);
    let row_bytes = (width as usize).checked_mul(bpc).context("PSD row overflow")?;
    let plane_bytes = row_bytes.checked_mul(height as usize).context("PSD plane overflow")?;
    let want_ch = match color_mode {
        1 => channels.min(2), // Grayscale (+ Alpha)
        3 => channels.min(4), // RGB (+ Alpha)
        4 => channels.min(5), // CMYK (+ Alpha)
        _ => bail!("{}", trf!("暂不支持 PSD 色彩模式 {color_mode}", "Unsupported PSD color mode {color_mode}")),
    };

    let mut planes: Vec<Vec<u8>> = Vec::with_capacity(want_ch);
    match compression {
        0 => {
            for ch in 0..want_ch {
                let off = pos + ch * plane_bytes;
                let slice = bytes.get(off..off + plane_bytes).context(tr!("PSD Raw 合成数据截断", "Truncated PSD raw composite data"))?;
                planes.push(slice.to_vec());
            }
        }
        1 => {
            let total_rows = channels.checked_mul(height as usize).context("PSD row count overflow")?;
            let count_size = if psb { 4usize } else { 2usize };
            let counts_bytes = total_rows.checked_mul(count_size).context("PSD RLE table overflow")?;
            let table = bytes.get(pos..pos + counts_bytes).context(tr!("PSD RLE 行长表截断", "Truncated PSD RLE byte count table"))?;
            let mut cursor = pos + counts_bytes;
            for ch in 0..channels {
                let mut plane = if ch < want_ch { Vec::with_capacity(plane_bytes) } else { Vec::new() };
                for y in 0..height as usize {
                    let row_idx = ch * (height as usize) + y;
                    let rlen = if psb {
                        u32_be(table, row_idx * 4).context(tr!("PSB RLE 行长表项截断", "Truncated PSB RLE row count"))? as usize
                    } else {
                        usize::from(u16_be(table, row_idx * 2).context(tr!("PSD RLE 行长表项截断", "Truncated PSD RLE row count"))?)
                    };
                    let row_src = bytes.get(cursor..cursor + rlen).context(tr!("PSD RLE 行数据截断", "Truncated PSD RLE scanline"))?;
                    cursor += rlen;
                    if ch < want_ch {
                        decode_packbits(row_src, &mut plane, row_bytes)?;
                    }
                }
                if ch < want_ch {
                    planes.push(plane);
                }
            }
        }
        other => bail!("{}", trf!("不支持的 PSD 合成压缩方式：{other}", "Unsupported PSD composite compression: {other}")),
    }

    let sample = |ch: usize, idx: usize| -> u8 {
        if bpc == 1 {
            planes[ch][idx]
        } else {
            planes[ch][idx * 2] // high byte of 16-bit big-endian sample
        }
    };

    let mut rgba = vec![0u8; npix * 4];
    match color_mode {
        1 => {
            let has_a = planes.len() >= 2;
            for i in 0..npix {
                let g = sample(0, i);
                let a = if has_a { sample(1, i) } else { 255 };
                let o = i * 4;
                rgba[o] = g;
                rgba[o + 1] = g;
                rgba[o + 2] = g;
                rgba[o + 3] = a;
            }
        }
        3 => {
            ensure!(planes.len() >= 3, "{}", tr!("RGB PSD 通道不足 3 个", "RGB PSD has fewer than 3 channels"));
            let has_a = planes.len() >= 4;
            for i in 0..npix {
                let o = i * 4;
                rgba[o] = sample(0, i);
                rgba[o + 1] = sample(1, i);
                rgba[o + 2] = sample(2, i);
                rgba[o + 3] = if has_a { sample(3, i) } else { 255 };
            }
        }
        4 => {
            ensure!(planes.len() >= 4, "{}", tr!("CMYK PSD 通道不足 4 个", "CMYK PSD has fewer than 4 channels"));
            let has_a = planes.len() >= 5;
            for i in 0..npix {
                // PSD stores CMYK inverted (0 = full ink, 255 = no ink).
                let c = f32::from(sample(0, i)) / 255.0;
                let m = f32::from(sample(1, i)) / 255.0;
                let y = f32::from(sample(2, i)) / 255.0;
                let k = f32::from(sample(3, i)) / 255.0;
                let o = i * 4;
                rgba[o] = (c * k * 255.0).round().clamp(0.0, 255.0) as u8;
                rgba[o + 1] = (m * k * 255.0).round().clamp(0.0, 255.0) as u8;
                rgba[o + 2] = (y * k * 255.0).round().clamp(0.0, 255.0) as u8;
                rgba[o + 3] = if has_a { sample(4, i) } else { 255 };
            }
        }
        _ => {}
    }

    Ok(Frame { width, height, channels: 4, pixels: rgba, delay_ms: 0 })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_raw_rgb_psd_composite() {
        let mut buf = Vec::new();
        buf.extend_from_slice(b"8BPS");
        buf.extend_from_slice(&1u16.to_be_bytes());
        buf.extend_from_slice(&[0u8; 6]);
        buf.extend_from_slice(&4u16.to_be_bytes()); // RGBA
        buf.extend_from_slice(&1u32.to_be_bytes()); // h=1
        buf.extend_from_slice(&2u32.to_be_bytes()); // w=2
        buf.extend_from_slice(&8u16.to_be_bytes()); // 8-bit
        buf.extend_from_slice(&3u16.to_be_bytes()); // RGB mode
        buf.extend_from_slice(&0u32.to_be_bytes()); // color mode len
        buf.extend_from_slice(&0u32.to_be_bytes()); // resources len
        buf.extend_from_slice(&0u32.to_be_bytes()); // layer/mask len
        buf.extend_from_slice(&0u16.to_be_bytes()); // raw compression
        buf.extend_from_slice(&[10, 20]); // R
        buf.extend_from_slice(&[30, 40]); // G
        buf.extend_from_slice(&[50, 60]); // B
        buf.extend_from_slice(&[255, 128]); // A
        let f = decode_composite(&buf).unwrap();
        assert_eq!((f.width, f.height), (2, 1));
        assert_eq!(f.pixels, vec![10, 30, 50, 255, 20, 40, 60, 128]);
    }
}
