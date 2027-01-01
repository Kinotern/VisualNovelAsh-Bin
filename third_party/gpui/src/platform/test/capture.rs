//! Diagnostic CPU compositor for a TestWindow. Never acquires a desktop surface.
use super::TestAtlasState;
use crate::{Bounds, Pixels, PrimitiveBatch, Rgba, ScaledPixels, VisualTestContext};
use image::{Rgb, RgbImage};

type Rect = Bounds<ScaledPixels>;

fn paint(img: &mut RgbImage, rect: Rect, clip: Rect, color: impl Fn(f32, f32) -> Rgba) {
    let area = rect.intersect(&clip);
    if area.is_empty() {
        return;
    }
    let x0 = area.origin.x.0.round().max(0.) as u32;
    let x1 = (area.origin.x.0 + area.size.width.0).round().min(img.width() as f32) as u32;
    let y0 = area.origin.y.0.round().max(0.) as u32;
    let y1 = (area.origin.y.0 + area.size.height.0).round().min(img.height() as f32) as u32;
    for y in y0..y1 {
        for x in x0..x1 {
            let c = color(x as f32 + 0.5 - rect.origin.x.0, y as f32 + 0.5 - rect.origin.y.0);
            if c.a <= 0. {
                continue;
            }
            let dst = img.get_pixel_mut(x, y);
            for (channel, v) in dst.0.iter_mut().zip([c.r, c.g, c.b]) {
                *channel = (v * 255. * c.a + *channel as f32 * (1. - c.a) + 0.5) as u8;
            }
        }
    }
}

fn sprite(img: &mut RgbImage, atlas: &TestAtlasState, tile: &crate::AtlasTile, rect: Rect, clip: Rect, tint: Option<Rgba>, opacity: f32) {
    let Some(bytes) = atlas.pixels.get(&tile.texture_id.index) else {
        return;
    };
    let w = tile.bounds.size.width.0 as usize;
    let h = tile.bounds.size.height.0 as usize;
    if w == 0 || h == 0 || bytes.len() != w * h * if tint.is_some() { 1 } else { 4 } {
        return;
    }
    paint(img, rect, clip, |x, y| {
        let u = ((x / rect.size.width.0 * w as f32) as usize).min(w - 1);
        let v = ((y / rect.size.height.0 * h as f32) as usize).min(h - 1);
        let i = v * w + u;
        if let Some(mut c) = tint {
            c.a *= bytes[i] as f32 / 255.;
            c
        } else {
            let p = &bytes[4 * i..];
            Rgba { r: p[2] as f32 / 255., g: p[1] as f32 / 255., b: p[0] as f32 / 255., a: opacity * p[3] as f32 / 255. }
        }
    });
}

impl VisualTestContext {
    /// Painted labels and explicit debug selectors in logical window pixels.
    pub fn frame_elements(&mut self) -> Vec<(String, Bounds<Pixels>)> {
        self.update(|w, _| w.rendered_frame.debug_bounds.iter().map(|(k, b)| (k.clone(), *b)).collect())
    }

    /// A diagnostic render of the last frame, not a GPU or desktop screenshot.
    /// Solid quads, glyphs, icons and bitmaps only; skips paths, shadows and surfaces.
    pub fn frame_image(&mut self) -> RgbImage {
        self.update(|w, _| {
            let size = w.viewport_size();
            let width = f32::from(size.width) as u32;
            let height = f32::from(size.height) as u32;
            let scale = w.scale_factor() as u32;
            let mut img = RgbImage::from_pixel(width * scale, height * scale, Rgb([0; 3]));
            let Some(test) = w.platform_window.as_test() else {
                return img;
            };
            let atlas = test.0.lock().sprite_atlas.clone();
            let state = atlas.0.lock();
            for batch in w.rendered_frame.scene.batches() {
                match batch {
                    PrimitiveBatch::Quads(qs) => {
                        for q in qs {
                            let bg = q.background.solid.to_rgb();
                            let border = q.border_color.to_rgb();
                            let e = q.border_widths;
                            let r = q.corner_radii;
                            let width = q.bounds.size.width.0;
                            let height = q.bounds.size.height.0;
                            paint(&mut img, q.bounds, q.content_mask.bounds, |x, y| {
                                let radius = match (x < width / 2., y < height / 2.) {
                                    (true, true) => r.top_left,
                                    (true, false) => r.bottom_left,
                                    (false, true) => r.top_right,
                                    (false, false) => r.bottom_right,
                                }
                                .0
                                .min(width / 2.)
                                .min(height / 2.);
                                let dx = (radius - x.min(width - x)).max(0.);
                                let dy = (radius - y.min(height - y)).max(0.);
                                if dx * dx + dy * dy > radius * radius {
                                    return Rgba { a: 0., ..bg };
                                }
                                if x < e.left.0 || y < e.top.0 || width - x < e.right.0 || height - y < e.bottom.0 { border } else { bg }
                            });
                        }
                    }
                    PrimitiveBatch::MonochromeSprites { sprites, .. } => {
                        for s in sprites {
                            sprite(&mut img, &state, &s.tile, s.bounds, s.content_mask.bounds, Some(s.color.to_rgb()), 1.);
                        }
                    }
                    PrimitiveBatch::PolychromeSprites { sprites, .. } => {
                        for s in sprites {
                            sprite(&mut img, &state, &s.tile, s.bounds, s.content_mask.bounds, None, s.opacity);
                        }
                    }
                    _ => {}
                }
            }
            image::imageops::resize(&img, width, height, image::imageops::FilterType::Triangle)
        })
    }
}
