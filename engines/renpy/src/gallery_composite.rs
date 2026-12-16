//! Lazy rendering of statically proven image definitions.
use crate::{catalog::Catalog, displayable::Recipe};
use anyhow::{Context, Result, ensure};
use std::path::Path;
use vnab_core::{
    Task,
    browse::Frame,
    engine::{GalleryExport, GalleryInfo, GalleryLayer, Shelf},
};

pub struct Layer {
    pub name: String,
    pub asset: Option<usize>,
    pub x: i32,
    pub y: i32,
    pub alpha: f32,
}
pub struct Composition {
    pub group: String,
    pub name: String,
    pub source: String,
    pub canvas: (u32, u32),
    pub layers: Vec<Layer>,
    pub ordinal: usize,
    pub problem: Option<String>,
}
impl Composition {
    pub fn new(c: &Catalog, name: String, source: String, recipe: Recipe, shelf: Shelf, ordinal: usize) -> Self {
        let family = name.split_whitespace().next().unwrap_or("image");
        let category = match shelf {
            Shelf::Sprite => "sprite",
            Shelf::Cg => "cg",
            Shelf::Other => "other",
        };
        let group = format!("image-definition/{category}/{family}");
        let layers: Vec<_> = recipe.parts.into_iter().map(|p| Layer { asset: c.resolve(&p.path), name: p.path, x: p.x, y: p.y, alpha: 1.0 }).collect();
        let missing = layers.iter().filter(|l| l.asset.is_none()).map(|l| l.name.as_str()).collect::<Vec<_>>();
        let problem = (!missing.is_empty()).then(|| format!("{}: {}", tr!("缺少图像", "Missing images"), missing.join(", ")));
        Self { group, name, source, canvas: recipe.canvas, layers, ordinal, problem }
    }
    pub fn frame(&self, c: &Catalog, task: &Task) -> Result<Frame> {
        task.check()?;
        ensure!(self.problem.is_none(), "{}", self.problem.as_deref().unwrap_or_default());
        let (w, h) = self.canvas;
        ensure!(w > 0 && h > 0 && w <= 32768 && h <= 32768 && u64::from(w) * u64::from(h) <= 64 * 1024 * 1024, "RenPy composite canvas limit");
        let mut canvas = image::RgbaImage::new(w, h);
        for layer in &self.layers {
            task.check()?;
            let f = c.assets[layer.asset.context("missing RenPy image")?].frame(task)?;
            let mut p = image::RgbaImage::from_raw(f.width, f.height, f.to_rgba()?).context("invalid RenPy layer pixels")?;
            if layer.alpha != 1.0 {
                ensure!(layer.alpha.is_finite() && (0.0..=1.0).contains(&layer.alpha), "invalid RenPy opacity");
                for pixel in p.pixels_mut() {
                    pixel.0[3] = (f32::from(pixel.0[3]) * layer.alpha).round() as u8;
                }
            }
            overlay(&mut canvas, &p, layer.x, layer.y, task)?;
        }
        task.check()?;
        Ok(Frame { width: w, height: h, channels: 4, pixels: canvas.into_raw(), delay_ms: 0 })
    }
    pub fn info(&self, c: &Catalog) -> GalleryInfo {
        GalleryInfo {
            group: self.group.clone(),
            kind: if self.group.starts_with("scene-cg/") {
                tr!("Ren’Py CG 合成", "Ren’Py CG assembly")
            } else {
                tr!("Ren’Py 静态图像定义", "Ren’Py static image definition")
            }
            .into(),
            canvas: self.canvas,
            frames: 1,
            layers: self
                .layers
                .iter()
                .map(|l| GalleryLayer {
                    name: l.asset.map_or_else(|| l.name.clone(), |i| c.assets[i].name.clone()),
                    offset: (l.x, l.y),
                    source: c.root.display().to_string(),
                    note: self.source.clone(),
                    ..Default::default()
                })
                .collect(),
            problem: self.problem.clone(),
        }
    }
    pub fn export(&self, c: &Catalog, out: &Path, options: &GalleryExport, task: &Task) -> Result<()> {
        let safe: String = self.name.chars().map(|c| if c.is_control() || "<>:\"/\\|?*".contains(c) { '_' } else { c }).take(100).collect();
        let dir = out.join("image-definitions");
        std::fs::create_dir_all(&dir)?;
        save_frame(self.frame(c, task)?, &dir.join(format!("{safe}_{}.png", self.ordinal)), options, task)
    }
}

/// Straight-alpha source-over with integer rounding. In particular, a source
/// over an empty pixel is copied exactly, retaining antialiased edge colors.
fn overlay(dst: &mut image::RgbaImage, src: &image::RgbaImage, x: i32, y: i32, task: &Task) -> Result<()> {
    let (x, y) = (i64::from(x), i64::from(y));
    for dy in y.max(0)..(y + i64::from(src.height())).min(i64::from(dst.height())) {
        if dy % 128 == 0 {
            task.check()?;
        }
        for dx in x.max(0)..(x + i64::from(src.width())).min(i64::from(dst.width())) {
            let s = src.get_pixel((dx - x) as u32, (dy - y) as u32);
            if s.0[3] == 0 {
                continue;
            }
            let d = dst.get_pixel_mut(dx as u32, dy as u32);
            if d.0[3] == 0 || s.0[3] == 255 {
                *d = *s;
                continue;
            }
            let sa = u32::from(s.0[3]);
            let da = u32::from(d.0[3]);
            let a = sa * 255 + da * (255 - sa);
            for i in 0..3 {
                d.0[i] = ((u32::from(s.0[i]) * sa * 255 + u32::from(d.0[i]) * da * (255 - sa) + a / 2) / a) as u8;
            }
            d.0[3] = ((a + 127) / 255) as u8;
        }
    }
    Ok(())
}

pub fn save_frame(f: Frame, dest: &Path, options: &GalleryExport, task: &Task) -> Result<()> {
    task.check()?;
    let mut rgba = image::RgbaImage::from_raw(f.width, f.height, f.to_rgba()?).context("invalid RenPy pixels")?;
    if let Some(bg) = &options.background {
        let mut b = image::RgbaImage::from_raw(bg.width, bg.height, bg.to_rgba()?).context("invalid background")?;
        image::imageops::overlay(&mut b, &rgba, 0, 0);
        rgba = b;
    } else if options.trim {
        let mut bounds = (rgba.width(), rgba.height(), 0, 0);
        for (x, y, p) in rgba.enumerate_pixels() {
            if y % 256 == 0 && x == 0 {
                task.check()?;
            }
            if p.0[3] != 0 {
                bounds.0 = bounds.0.min(x);
                bounds.1 = bounds.1.min(y);
                bounds.2 = bounds.2.max(x + 1);
                bounds.3 = bounds.3.max(y + 1);
            }
        }
        if bounds.2 > bounds.0 && bounds.3 > bounds.1 {
            rgba = image::imageops::crop_imm(&rgba, bounds.0, bounds.1, bounds.2 - bounds.0, bounds.3 - bounds.1).to_image();
        }
    }
    task.check()?;
    rgba.save(dest)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn alpha_edges_and_negative_offsets_are_preserved() -> Result<()> {
        let mut dst = image::RgbaImage::new(2, 1);
        let src = image::RgbaImage::from_fn(2, 1, |x, _| if x == 0 { image::Rgba([255, 0, 0, 255]) } else { image::Rgba([190, 76, 110, 232]) });
        overlay(&mut dst, &src, -1, 0, &Task::silent())?;
        ensure!(dst.get_pixel(0, 0).0 == [190, 76, 110, 232]);
        ensure!(dst.get_pixel(1, 0).0 == [0, 0, 0, 0]);
        let mut dst = image::RgbaImage::from_pixel(1, 1, image::Rgba([0, 0, 255, 128]));
        let src = image::RgbaImage::from_pixel(1, 1, image::Rgba([255, 0, 0, 128]));
        overlay(&mut dst, &src, 0, 0, &Task::silent())?;
        ensure!(dst.get_pixel(0, 0).0 == [170, 0, 85, 192]);
        Ok(())
    }
}
