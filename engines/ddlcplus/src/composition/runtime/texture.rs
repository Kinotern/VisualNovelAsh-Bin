//! The shipped im.Crop / im.FactorScale path used by textured RectStatic.
use super::{Program, expression::Arg};
use anyhow::{Context, Result, ensure};
use vnab_core::{
    Task,
    browse::Frame,
    scene::{Sampling, Texture, Wrap},
};
use vnab_unity_browser::gallery::UnityGallery;
pub(super) fn recipe(p: &Program, arg: &Arg) -> Result<(String, [u32; 2])> {
    let Arg::Call(scale) = arg else { anyhow::bail!("noise texture must be an image constructor") };
    ensure!(scale.name == "im.FactorScale" && scale.named.is_empty() && scale.args.len() == 2, "unverified noise texture operation");
    let Some(Arg::Call(crop)) = scale.args.first() else { anyhow::bail!("im.FactorScale requires im.Crop texture") };
    ensure!(crop.name == "im.Crop" && crop.named.is_empty() && crop.args.len() == 2, "unverified crop operation");
    let source = p.asset(crop.string(0, "asset")?)?;
    let Some(Arg::Array(values)) = crop.args.get(1) else { anyhow::bail!("crop rectangle missing") };
    ensure!(values.len() == 4, "crop requires four coordinates");
    let mut rect = [0u32; 4];
    for (i, v) in values.iter().enumerate() {
        let Arg::Number(v) = v else { anyhow::bail!("crop coordinate is not numeric") };
        ensure!(v.is_finite() && *v >= 0. && *v <= 8192., "crop coordinate out of bounds");
        rect[i] = *v as u32;
    }
    let factor = scale.number(1, "scale", 1.)?;
    ensure!(factor.is_finite() && factor > 0. && factor <= 16., "invalid noise texture scale");
    let size = [(rect[2] as f32 * factor as f32) as u32, (rect[3] as f32 * factor as f32) as u32];
    ensure!(size.iter().all(|&n| n > 0 && n <= 8192), "noise texture output exceeds limit");
    Ok((format!("runtime:crop:{}:{}:{}:{}:{}:{}:{source}", rect[0], rect[1], rect[2], rect[3], size[0], size[1]), size))
}
pub(super) fn load(raw: &UnityGallery, key: &str, task: &Task) -> Result<Texture> {
    let mut fields = key.strip_prefix("runtime:crop:").context("invalid crop recipe")?.splitn(7, ':');
    let mut n = [0u32; 6];
    for value in &mut n {
        *value = fields.next().context("crop recipe field missing")?.parse()?;
        ensure!(*value <= 8192, "crop recipe exceeds limit")
    }
    let source = fields.next().context("crop recipe source missing")?;
    let src = raw.composition_raw_texture(source, task)?.frame;
    let pixels = crop_scale(&src, [n[0], n[1], n[2], n[3]], [n[4], n[5]], task)?;
    Ok(Texture { frame: Frame { width: n[4], height: n[5], channels: 4, delay_ms: 0, pixels }, sampling: Sampling { linear: true, wrap: [Wrap::Repeat; 2] } })
}
fn crop_scale(src: &Frame, rect: [u32; 4], size: [u32; 2], task: &Task) -> Result<Vec<u8>> {
    let [x, y, w, h] = rect;
    let [nw, nh] = size;
    ensure!(w > 0 && h > 0 && nw > 0 && nh > 0 && x + w <= src.width && y + h <= src.height, "crop outside source texture");
    let mut pixels = vec![0; nw as usize * nh as usize * 4];
    let rx = w as f32 / nw as f32;
    let ry = h as f32 / nh as f32;
    for dy in 0..nh {
        task.check()?;
        for dx in 0..nw {
            // Preserve the game's PointSampleResize indexing, including its swapped
            // ratios/oldHeight stride. Do not silently substitute a corrected scaler.
            let index = ((nh - 1 - dy) as f32 * rx * h as f32) as usize + (dx as f32 * ry) as usize;
            ensure!(index < (w as usize * h as usize), "game texture scaler indexes outside crop");
            let sx = index % w as usize;
            let sy = h as usize - 1 - index / w as usize;
            let at = ((y as usize + sy) * src.width as usize + x as usize + sx) * 4;
            let to = (dy as usize * nw as usize + dx as usize) * 4;
            pixels[to..to + 4].copy_from_slice(&src.pixels[at..at + 4]);
        }
    }
    Ok(pixels)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn unity_bottom_up_point_resize_retains_its_original_sample_phase() {
        let mut pixels = vec![];
        for y in 0..4 {
            for x in 0..4 {
                pixels.extend_from_slice(&[x, y, 0, 255])
            }
        }
        let f = Frame { width: 4, height: 4, channels: 4, delay_ms: 0, pixels };
        let out = crop_scale(&f, [0, 0, 4, 4], [2, 2], &Task::silent()).unwrap();
        assert_eq!(out, vec![0, 1, 0, 255, 2, 1, 0, 255, 0, 3, 0, 255, 2, 3, 0, 255]);
    }
}
