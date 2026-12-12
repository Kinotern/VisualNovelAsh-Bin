//! 把一页 SPM 的 chip 切片组合成可逐层查看的画布。

use std::sync::Arc;

use anyhow::{Result, bail, ensure};
use vnab_core::browse::{Frame, LayerInfo, LayerSource, Layered};
use vnab_core::{tr, trf};

use crate::spm::{Chip, Page, Spm};

#[derive(Clone)]
struct Placed {
    image: Frame,
    left: i32,
    top: i32,
}

struct Source {
    width: u32,
    height: u32,
    // Index order matches the GUI panel: top layer first.
    layers: Vec<Placed>,
}

impl LayerSource for Source {
    fn compose(&self, own: &[bool]) -> Result<Frame> {
        ensure!(own.len() == self.layers.len(), "{}", tr!("SPM 图层可见性数组长度不符", "SPM layer visibility count mismatch"));
        let mut pixels = vec![0u8; self.width as usize * self.height as usize * 4];
        for (layer, visible) in self.layers.iter().zip(own).rev() {
            if !visible {
                continue;
            }
            for y in 0..layer.image.height as i32 {
                let dy = layer.top + y;
                if dy < 0 || dy >= self.height as i32 {
                    continue;
                }
                for x in 0..layer.image.width as i32 {
                    let dx = layer.left + x;
                    if dx < 0 || dx >= self.width as i32 {
                        continue;
                    }
                    let si = ((y as u32 * layer.image.width + x as u32) * 4) as usize;
                    let di = ((dy as u32 * self.width + dx as u32) * 4) as usize;
                    let sa = u32::from(layer.image.pixels[si + 3]);
                    let da = u32::from(pixels[di + 3]);
                    let out_a = sa + (da * (255 - sa) + 127) / 255;
                    if out_a == 0 {
                        continue;
                    }
                    for c in 0..3 {
                        let src = u32::from(layer.image.pixels[si + c]);
                        let dst = u32::from(pixels[di + c]);
                        let mixed = src * sa + (dst * da * (255 - sa) + 127) / 255;
                        pixels[di + c] = ((mixed + out_a / 2) / out_a).min(255) as u8;
                    }
                    pixels[di + 3] = out_a as u8;
                }
            }
        }
        Ok(Frame { width: self.width, height: self.height, channels: 4, pixels, delay_ms: 0 })
    }

    fn layer(&self, index: usize) -> Result<Frame> {
        Ok(self.layers.get(index).ok_or_else(|| anyhow::anyhow!("{}", trf!("SPM 图层 {index} 越界", "SPM layer {index} out of bounds")))?.image.clone())
    }
}

fn crop_scale(atlas: &Frame, chip: &Chip) -> Result<Frame> {
    let [sx0, sy0, sx1, sy1] = chip.src;
    let [dx0, dy0, dx1, dy1] = chip.dst;
    let (sw, sh, dw, dh) = (sx1 - sx0, sy1 - sy0, dx1 - dx0, dy1 - dy0);
    if sw <= 0 || sh <= 0 || dw <= 0 || dh <= 0 || dw > 8192 || dh > 8192 {
        bail!("{}", tr!("SPM 切片矩形无效", "invalid SPM chip rectangle"));
    }
    if sx0 < 0 || sy0 < 0 || sx1 > atlas.width as i32 || sy1 > atlas.height as i32 {
        bail!("{}", trf!("SPM 切片超出图集 {}×{}", "SPM chip exceeds atlas {}×{}", atlas.width, atlas.height));
    }
    let mut pixels = vec![0u8; dw as usize * dh as usize * 4];
    for y in 0..dh {
        let sy = sy0 + y * sh / dh;
        for x in 0..dw {
            let sx = sx0 + x * sw / dw;
            let src = ((sy as u32 * atlas.width + sx as u32) * 4) as usize;
            let dst = ((y * dw + x) * 4) as usize;
            pixels[dst..dst + 4].copy_from_slice(&atlas.pixels[src..src + 4]);
        }
    }
    Ok(Frame { width: dw as u32, height: dh as u32, channels: 4, pixels, delay_ms: 0 })
}

pub fn build(spm: &Spm, page_index: usize, mut atlas: impl FnMut(&str) -> Result<Arc<Frame>>) -> Result<Layered> {
    let page: &Page =
        spm.pages.get(page_index).ok_or_else(|| anyhow::anyhow!("{}", trf!("SPM 页 {page_index} 越界", "SPM page {page_index} out of bounds")))?;
    if page.chip_rows.is_empty() {
        bail!("{}", trf!("SPM 页 {page_index} 没有切片", "SPM page {page_index} has no chips"));
    }
    let min_x = page.chip_rows.iter().map(|c| c.dst[0]).min().unwrap_or(0);
    let min_y = page.chip_rows.iter().map(|c| c.dst[1]).min().unwrap_or(0);
    let max_x = page.chip_rows.iter().map(|c| c.dst[2]).max().unwrap_or(page.width);
    let max_y = page.chip_rows.iter().map(|c| c.dst[3]).max().unwrap_or(page.height);
    let width = page.width.max(max_x - min_x);
    let height = page.height.max(max_y - min_y);
    if width <= 0 || height <= 0 || width > 8192 || height > 8192 {
        bail!("{}", tr!("SPM 画布尺寸无效", "invalid SPM canvas size"));
    }
    let mut layers = Vec::new();
    let mut placed = Vec::new();
    let mut cache = std::collections::HashMap::<String, Arc<Frame>>::new();
    for (i, chip) in page.chip_rows.iter().enumerate().rev() {
        let image_name = spm
            .images
            .get(chip.image_no as usize)
            .ok_or_else(|| anyhow::anyhow!("{}", trf!("SPM 图集编号 {} 无效", "invalid SPM atlas index {}", chip.image_no)))?;
        if !cache.contains_key(image_name) {
            cache.insert(image_name.clone(), atlas(image_name)?);
        }
        let frame = crop_scale(&cache[image_name], chip)?;
        let left = chip.dst[0] - min_x;
        let top = chip.dst[1] - min_y;
        layers.push(LayerInfo {
            name: trf!("切片 {i} · {image_name}", "chip {i} · {image_name}"),
            parent: None,
            group: false,
            left: i64::from(left),
            top: i64::from(top),
            width: i64::from(frame.width),
            height: i64::from(frame.height),
            opacity: 255,
            visible: true,
            blend: "normal".into(),
            blend_title: tr!("正常", "Normal").into(),
            pixels: true,
            note: None,
            label: None,
            exclusive: false,
            placeholder: false,
            props: vec![
                ("srcRect".into(), format!("{:?}", chip.src)),
                ("dstRect".into(), format!("{:?}", chip.dst)),
                ("drawOption".into(), format!("0x{:X} / 0x{:X}", chip.draw_option, chip.draw_option_value)),
            ],
        });
        placed.push(Placed { image: frame, left, top });
    }
    let source = Arc::new(Source { width: width as u32, height: height as u32, layers: placed });
    let composite = source.compose(&vec![true; layers.len()])?;
    let layered = Layered { width: width as u32, height: height as u32, layers, composite, source, export_dir: None };
    layered.check()?;
    Ok(layered)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crop_and_compose() {
        let atlas = Frame { width: 2, height: 1, channels: 4, pixels: vec![255, 0, 0, 255, 0, 255, 0, 255], delay_ms: 0 };
        let chip = Chip { image_no: 0, src: [1, 0, 2, 1], dst: [0, 0, 2, 1], ..Chip::default() };
        let spm = Spm { images: vec!["a.png".into()], pages: vec![Page { width: 2, height: 1, chip_rows: vec![chip], ..Page::default() }], ..Spm::default() };
        let l = build(&spm, 0, |_| Ok(Arc::new(atlas.clone()))).unwrap();
        assert_eq!(l.composite.pixels, [0, 255, 0, 255, 0, 255, 0, 255]);
        assert_eq!(l.source.compose(&[false]).unwrap().pixels, [0; 8]);
    }
}
