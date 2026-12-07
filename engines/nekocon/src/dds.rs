//! DX10 BC7 DDS stored by NekoConne. The top mip is decoded on demand.
use anyhow::{Context, Result, ensure};
use vnab_core::browse::Frame;

pub fn decode(data: &[u8]) -> Result<Frame> {
    ensure!(data.len() >= 148 && data.starts_with(b"DDS "), "DDS header is incomplete");
    let u32at = |at: usize| -> u32 { u32::from_le_bytes(data[at..at + 4].try_into().unwrap_or([0; 4])) };
    let (height, width) = (u32at(12), u32at(16));
    ensure!(width > 0 && height > 0 && width <= 16384 && height <= 16384, "invalid DDS dimensions {width}x{height}");
    ensure!(&data[84..88] == b"DX10", "only DX10 DDS is supported");
    let dxgi = u32at(128);
    ensure!(dxgi == 98 || dxgi == 99, "unsupported DXGI format {dxgi}");
    let (w, h) = (width as usize, height as usize);
    let (bw, bh) = (w.div_ceil(4), h.div_ceil(4));
    let need = bw.checked_mul(bh).and_then(|n| n.checked_mul(16)).context("DDS size overflow")?;
    let src = data.get(148..148 + need).context("DDS BC7 payload is truncated")?;
    let mut pixels = vec![0u8; w.checked_mul(h).and_then(|n| n.checked_mul(4)).context("DDS pixel size overflow")?];
    let mut tile = [0u8; 64];
    for by in 0..bh {
        for bx in 0..bw {
            let start = (by * bw + bx) * 16;
            bcdec_rs::bc7(&src[start..start + 16], &mut tile, 16);
            for y in 0..4 {
                if by * 4 + y >= h {
                    break;
                }
                for x in 0..4 {
                    if bx * 4 + x >= w {
                        break;
                    }
                    let to = ((by * 4 + y) * w + bx * 4 + x) * 4;
                    pixels[to..to + 4].copy_from_slice(&tile[(y * 4 + x) * 4..(y * 4 + x + 1) * 4]);
                }
            }
        }
    }
    let stride = w * 4;
    for y in 0..h / 2 {
        let a = y * stride;
        let b = (h - 1 - y) * stride;
        for x in 0..stride {
            pixels.swap(a + x, b + x);
        }
    }
    Ok(Frame { width, height, channels: 4, pixels, delay_ms: 0 })
}
