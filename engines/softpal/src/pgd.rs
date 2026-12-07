//! GE-PGD and PGD3 image decoding for the PAC contents used by koikake.
//! PGD3 stores an XOR difference against a named GE-PGD baseline.

use anyhow::{Context, Result, bail, ensure};
use vnab_core::browse::Frame;

const MAX_PIXELS: usize = 40_000_000;
const MAX_UNPACKED: usize = 192 * 1024 * 1024;

fn u16_at(data: &[u8], at: usize) -> Result<u16> {
    Ok(u16::from_le_bytes(data.get(at..at + 2).context("short PGD header")?.try_into()?))
}
fn u32_at(data: &[u8], at: usize) -> Result<u32> {
    Ok(u32::from_le_bytes(data.get(at..at + 4).context("short PGD header")?.try_into()?))
}

fn geometry(width: u32, height: u32) -> Result<usize> {
    let n = (width as usize).checked_mul(height as usize).context("PGD dimensions overflow")?;
    ensure!(width > 0 && height > 0 && n <= MAX_PIXELS, "{}", tr!("PGD 图像尺寸无效", "invalid PGD image dimensions"));
    Ok(n)
}

pub fn is_pgd(bytes: &[u8]) -> bool {
    bytes.starts_with(b"GE ") || bytes.starts_with(b"PGD3")
}

pub fn base_name(data: &[u8]) -> Result<Option<String>> {
    if !data.starts_with(b"PGD3") {
        return Ok(None);
    }
    let raw = data.get(0x0e..0x30).context("short PGD3 header")?;
    let end = raw.iter().position(|&b| b == 0).unwrap_or(raw.len());
    let (name, _, bad) = encoding_rs::SHIFT_JIS.decode(&raw[..end]);
    ensure!(!bad && !name.is_empty() && !name.contains(['/', '\\', ':']), "{}", tr!("PGD3 底图名称无效", "invalid PGD3 baseline name"));
    Ok(Some(name.into_owned()))
}

fn unpack(data: &[u8], at: usize) -> Result<Vec<u8>> {
    let length = u32_at(data, at)? as usize;
    ensure!(length > 0 && length <= MAX_UNPACKED, "{}", tr!("PGD 解压尺寸无效", "invalid PGD unpacked size"));
    let mut src = at + 8;
    let mut dst = Vec::with_capacity(length);
    let mut ctl: u16 = 2;
    while dst.len() < length {
        ctl >>= 1;
        if ctl == 1 {
            ctl = u16::from(*data.get(src).context("short PGD control stream")?) | 0x100;
            src += 1;
        }
        if ctl & 1 == 0 {
            let count = *data.get(src).context("short PGD literal count")? as usize;
            src += 1;
            ensure!(count > 0 && count <= length - dst.len(), "{}", tr!("PGD 字面段长度无效", "invalid PGD literal length"));
            dst.extend_from_slice(data.get(src..src + count).context("short PGD literal stream")?);
            src += count;
        } else {
            let token = u16_at(data, src)?;
            src += 2;
            let mut count = usize::from(token & 7);
            if token & 8 == 0 {
                count = (count << 8) | usize::from(*data.get(src).context("short PGD match length")?);
                src += 1;
            }
            count += 4;
            let distance = usize::from(token >> 4);
            ensure!(distance > 0 && distance <= dst.len() && count <= length - dst.len(), "{}", tr!("PGD 回溯段越界", "PGD back-reference out of bounds"));
            for _ in 0..count {
                let value = dst[dst.len() - distance];
                dst.push(value);
            }
        }
    }
    Ok(dst)
}

fn pal(input: &[u8], header: usize, width: u32, height: u32, bpp: usize) -> Result<Vec<u8>> {
    let pixels = geometry(width, height)?;
    ensure!(matches!(bpp, 3 | 4), "{}", tr!("PGD 像素深度不支持", "unsupported PGD pixel depth"));
    let stride = (width as usize).checked_mul(bpp).context("PGD stride overflow")?;
    let flags = input.get(header..header + height as usize).context("short PGD row flags")?;
    let mut src = header + height as usize;
    let mut out = vec![0u8; pixels * bpp];
    for (row, &flag) in flags.iter().enumerate() {
        let dst = row * stride;
        let (prior, current) = out.split_at_mut(dst);
        let row_out = &mut current[..stride];
        if flag & 1 != 0 {
            row_out[..bpp].copy_from_slice(input.get(src..src + bpp).context("short PGD first pixel")?);
            src += bpp;
            for x in bpp..stride {
                row_out[x] = row_out[x - bpp].wrapping_sub(*input.get(src).context("short PGD row")?);
                src += 1;
            }
        } else if flag & 2 != 0 {
            ensure!(row > 0, "{}", tr!("PGD 首行不能引用上一行", "first PGD row references previous row"));
            for x in 0..stride {
                row_out[x] = prior[dst - stride + x].wrapping_sub(*input.get(src).context("short PGD row")?);
                src += 1;
            }
        } else {
            row_out[..bpp].copy_from_slice(input.get(src..src + bpp).context("short PGD first pixel")?);
            src += bpp;
            ensure!(row > 0 || stride == bpp, "{}", tr!("PGD 首行预测方式无效", "invalid first PGD row predictor"));
            for x in bpp..stride {
                let above = prior[dst - stride + x] as u16;
                let left = row_out[x - bpp] as u16;
                row_out[x] = (((above + left) / 2) as u8).wrapping_sub(*input.get(src).context("short PGD row")?);
                src += 1;
            }
        }
    }
    Ok(out)
}

fn to_rgba(bgra: &[u8], bpp: usize, width: u32, height: u32) -> Result<Frame> {
    let pixels = geometry(width, height)?;
    ensure!(bgra.len() == pixels * bpp, "{}", tr!("PGD 像素数据长度不符", "PGD pixel data length mismatch"));
    let mut out = Vec::with_capacity(pixels * 4);
    for pixel in bgra.chunks_exact(bpp) {
        out.extend_from_slice(&[pixel[2], pixel[1], pixel[0], if bpp == 4 { pixel[3] } else { 255 }]);
    }
    Ok(Frame { width, height, channels: 4, pixels: out, delay_ms: 0 })
}

pub fn decode_ge(data: &[u8]) -> Result<Frame> {
    ensure!(data.starts_with(b"GE "), "{}", tr!("不是 GE-PGD 底图", "not a GE-PGD baseline"));
    let width = u32_at(data, 0x0c)?;
    let height = u32_at(data, 0x10)?;
    let pixels = geometry(width, height)?;
    let method = u16_at(data, 0x1c)?;
    let unpacked = unpack(data, 0x20)?;
    match method {
        1 => {
            ensure!(unpacked.len() == pixels * 4, "{}", tr!("PGD 平面像素长度不符", "invalid planar PGD size"));
            let mut out = Vec::with_capacity(pixels * 4);
            for i in 0..pixels {
                out.extend_from_slice(&[unpacked[i + pixels], unpacked[i + 2 * pixels], unpacked[i + 3 * pixels], unpacked[i]]);
            }
            Ok(Frame { width, height, channels: 4, pixels: out, delay_ms: 0 })
        }
        3 => {
            ensure!(unpacked.len() >= 8, "{}", tr!("PGD 像素头不完整", "short PGD pixel header"));
            let bpp = u16_at(&unpacked, 2)? as usize / 8;
            let (inner_w, inner_h) = (u32::from(u16_at(&unpacked, 4)?), u32::from(u16_at(&unpacked, 6)?));
            ensure!((inner_w, inner_h) == (width, height), "{}", tr!("PGD 内外尺寸不符", "PGD dimensions disagree"));
            to_rgba(&pal(&unpacked, 8, width, height, bpp)?, bpp, width, height)
        }
        _ => bail!("{}", trf!("不支持 PGD 压缩方式 {method}", "unsupported PGD compression method {method}")),
    }
}

pub fn decode(data: &[u8], mut baseline: impl FnMut(&str) -> Result<Vec<u8>>) -> Result<Frame> {
    let Some(name) = base_name(data)? else { return decode_ge(data) };
    let base = baseline(&name)?;
    let mut frame = decode_ge(&base)?;
    let (x, y) = (u32::from(u16_at(data, 4)?), u32::from(u16_at(data, 6)?));
    let (width, height) = (u32::from(u16_at(data, 8)?), u32::from(u16_at(data, 0x0a)?));
    let bpp = u16_at(data, 0x0c)? as usize / 8;
    let _ = geometry(width, height)?;
    ensure!(x + width <= frame.width && y + height <= frame.height, "{}", tr!("PGD3 差分超出底图", "PGD3 overlay exceeds baseline"));
    let overlay = pal(&unpack(data, 0x30)?, 0, width, height, bpp)?;
    for row in 0..height as usize {
        for col in 0..width as usize {
            let src = (row * width as usize + col) * bpp;
            let dst = (((y as usize + row) * frame.width as usize) + x as usize + col) * 4;
            frame.pixels[dst] ^= overlay[src + 2];
            frame.pixels[dst + 1] ^= overlay[src + 1];
            frame.pixels[dst + 2] ^= overlay[src];
            if bpp == 4 {
                frame.pixels[dst + 3] ^= overlay[src + 3];
            }
        }
    }
    Ok(frame)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_invalid_back_reference() {
        let mut data = vec![0; 0x2b];
        data[0x20..0x24].copy_from_slice(&4u32.to_le_bytes());
        data[0x28] = 1;
        data[0x29] = 0;
        data[0x2a] = 0;
        assert!(unpack(&data, 0x20).is_err());
    }
}
