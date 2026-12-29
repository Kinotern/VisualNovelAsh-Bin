//! Windows cooked top mip: read the Zen bulk map, not the first apparent pixel signature.
use crate::{
    game::Store,
    read::{Reader, bytes, u},
    zen::Package,
};
use anyhow::{Context, Result, bail, ensure};
use image::RgbaImage;
#[derive(Debug, Clone)]
pub struct Texture {
    pub w: usize,
    pub h: usize,
    pub slices: usize,
    format: String,
    offset: usize,
    stride: usize,
    border: usize,
    pub external: bool,
}

impl Texture {
    pub fn parse(pkg: &Package, x: &[u8]) -> Result<Self> {
        let e = pkg.export("Texture2D").or_else(|_| pkg.export("Texture2DArray"))?;
        let data = x.get(e.offset..).context("missing texture")?;
        let data = &data[..e.len.min(data.len())];
        let (offset, len, flags) = pkg.first_bulk()?;
        let external = match flags {
            72 => false,
            66817 => true,
            _ => bail!("unsupported bulk flags {flags}"),
        };
        let pos = data.windows(3).take(1024).position(|s| s == b"PF_").context("texture format")?;
        ensure!(pos >= 16);
        let (w, h) = (u(data, pos - 16)?, u(data, pos - 12)?);
        let slices = u(data, pos - 8)? & 0x1fff_ffff;
        ensure!(w > 0 && h > 0 && w * h <= 32_000_000 && (1..=512).contains(&slices));
        let n = u(data, pos - 4)?;
        ensure!((2..=48).contains(&n));
        let fmt = std::str::from_utf8(bytes(data, pos, n - 1)?)?;
        ensure!(bytes(data, pos + n - 1, 1)? == [0] && pkg.names.iter().any(|s| s == fmt));
        let stride = mip_bytes(fmt, w, h)?;
        ensure!(len <= 256 << 20);
        if external && slices == 1 && len != stride {
            let (border, skip, stride) = single_tile(&data[pos + n..], fmt, w, h, len)?;
            let offset = offset.checked_add(skip).context("VT offset")?;
            return Ok(Self { w, h, slices, format: fmt.into(), offset, stride, border, external });
        }
        ensure!(len == stride * slices, "mip size mismatch {w}x{h} {fmt} {len}");
        let offset = if external {
            offset
        } else {
            ensure!(offset.checked_add(len).is_some_and(|end| end <= e.len));
            e.offset.checked_add(offset).context("mip start")?
        };
        Ok(Self { w, h, slices, format: fmt.into(), offset, stride, border: 0, external })
    }
    pub fn load(&self, store: &Store, key: &str) -> Result<Vec<u8>> {
        let size = self.offset.checked_add(self.stride * self.slices).context("texture length")?;
        let path = if self.external { format!("{}.ubulk", key.strip_suffix(".uasset").context("bulk name")?) } else { key.to_string() };
        let raw = store.get(&path, size)?;
        ensure!(raw.len() == size, "short mip: {key}");
        Ok(raw)
    }
    pub fn rgba(&self, raw: &[u8], slice: usize) -> Result<RgbaImage> {
        ensure!(slice < self.slices);
        let (w, h) = (self.w + 2 * self.border, self.h + 2 * self.border);
        let start = self.offset.checked_add(self.stride * slice).context("texture slice")?;
        let data = bytes(raw, start, self.stride)?;
        let mut out = vec![0u8; w * h * 4];
        match self.format.as_str() {
            "PF_B8G8R8A8" => {
                out.copy_from_slice(data);
                for p in out.as_chunks_mut::<4>().0.iter_mut() {
                    p.swap(0, 2)
                }
            }
            "PF_FloatRGBA" => {
                for (dst, src) in out.iter_mut().zip(data.as_chunks::<2>().0) {
                    *dst = display_channel(half::f16::from_le_bytes(*src).to_f32());
                }
            }
            "PF_G8" => {
                for (p, &g) in out.as_chunks_mut::<4>().0.iter_mut().zip(data) {
                    p.copy_from_slice(&[g, g, g, 255])
                }
            }
            fmt => {
                let stride = if fmt == "PF_DXT1" { 8 } else { 16 };
                for (i, b) in data.chunks_exact(stride).enumerate() {
                    let mut tile = [0; 64];
                    match fmt {
                        "PF_BC7" => bcdec_rs::bc7(b, &mut tile, 16),
                        "PF_BC6H" => {
                            let mut rgb = [0.0; 48];
                            bcdec_rs::bc6h_float(b, &mut rgb, 12, false);
                            for (p, &color) in tile.as_chunks_mut::<4>().0.iter_mut().zip(rgb.as_chunks::<3>().0) {
                                let [r, g, b] = color.map(display_channel);
                                *p = [r, g, b, 255];
                            }
                        }
                        "PF_DXT5" => bcdec_rs::bc3(b, &mut tile, 16),
                        "PF_DXT1" => bcdec_rs::bc1(b, &mut tile, 16),
                        "PF_BC5" => {
                            let mut rg = [0; 32];
                            bcdec_rs::bc5(b, &mut rg, 8, false);
                            for (p, xy) in tile.as_chunks_mut::<4>().0.iter_mut().zip(rg.as_chunks::<2>().0) {
                                p.copy_from_slice(&[xy[0], xy[1], 0, 255]);
                            }
                        }
                        _ => bail!("unsupported {fmt}"),
                    }
                    let x = (i % w.div_ceil(4)) * 4;
                    let y = (i / w.div_ceil(4)) * 4;
                    let n = (w - x).min(4) * 4;
                    for dy in 0..(h - y).min(4) {
                        let dst = ((y + dy) * w + x) * 4;
                        out[dst..dst + n].copy_from_slice(&tile[dy * 16..dy * 16 + n]);
                    }
                }
            }
        }
        let img = RgbaImage::from_raw(w as u32, h as u32, out).context("invalid texture")?;
        if self.border == 0 {
            return Ok(img);
        }
        let b = self.border as u32;
        Ok(image::imageops::crop_imm(&img, b, b, self.w as u32, self.h as u32).to_image())
    }
    pub fn label(&self) -> String {
        format!("{} × {} · {}", self.w, self.h, self.format)
    }
}

// Linear 8-bit inspection of HDR data, not an in-game tone map.
fn display_channel(x: f32) -> u8 {
    (x.clamp(0.0, 1.0) * 255.0).round() as u8
}

fn mip_bytes(fmt: &str, w: usize, h: usize) -> Result<usize> {
    let tiles = w.div_ceil(4) * h.div_ceil(4);
    Ok(match fmt {
        "PF_DXT1" => tiles * 8,
        "PF_DXT5" | "PF_BC5" | "PF_BC7" | "PF_BC6H" => tiles * 16,
        "PF_FloatRGBA" => w * h * 8,
        "PF_B8G8R8A8" => w * h * 4,
        "PF_G8" => w * h,
        _ => bail!("unknown {fmt}"),
    })
}

// Cooked one-layer, one-page virtual texture. Every mip has its own full
// physical tile (including the gutter), all stored in the same chunk.
fn single_tile(data: &[u8], fmt: &str, w: usize, h: usize, len: usize) -> Result<(usize, usize, usize)> {
    let mut r = Reader(data);
    ensure!(r.next()? == 0 && r.next()? == 0 && r.next()? == 1, "not a virtual texture");
    for _ in 0..4 {
        ensure!(r.next()? == 1, "multi-page VT");
    }
    let tile = r.count(4096)?;
    let border = r.count(64)?;
    ensure!(tile == w && tile == h && tile.is_power_of_two() && r.next()? == 1);
    let size = tile + border * 2;
    let stride = mip_bytes(fmt, size, size)?;
    ensure!(r.next()? == stride, "VT tile size");
    let mips = r.count(32)?;
    ensure!(mips == tile.ilog2() as usize + 1 && r.next()? == w && r.next()? == h);
    ensure!(r.next()? == mips);
    for _ in 0..mips {
        ensure!(r.next()? == 0, "multi-chunk VT");
    }
    ensure!(r.next()? == mips);
    let start = r.next()?;
    ensure!(start == 4 && start + mips * stride == len, "VT chunk size");
    for i in 1..mips {
        ensure!(r.next()? == start + i * stride, "VT mip offset");
    }
    Ok((border, start, stride))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn vt_checks_offsets_and_crops_gutter() -> Result<()> {
        let mut header: Vec<u8> = [0u32, 0, 1, 1, 1, 1, 1, 2, 1, 1, 16, 2, 2, 2, 2, 0, 0, 2, 4, 20].into_iter().flat_map(u32::to_le_bytes).collect();
        let (border, offset, stride) = single_tile(&header, "PF_G8", 2, 2, 36)?;
        let t = Texture { w: 2, h: 2, slices: 1, format: "PF_G8".into(), offset, stride, border, external: true };
        let raw: Vec<u8> = (0..36).collect();
        let image = t.rgba(&raw, 0)?;
        assert_eq!(image.dimensions(), (2, 2));
        assert_eq!(image.pixels().map(|p| p[0]).collect::<Vec<_>>(), [9, 10, 13, 14]);
        assert!(t.rgba(&raw[..19], 0).is_err());
        header[76] = 19;
        assert!(single_tile(&header, "PF_G8", 2, 2, 36).is_err());
        Ok(())
    }
}
