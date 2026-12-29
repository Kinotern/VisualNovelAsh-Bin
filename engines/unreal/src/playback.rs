use crate::{
    assets::{Asset, Catalog},
    game::Store,
};
use anyhow::{Context, Result, bail, ensure};
use image::{RgbaImage, imageops};
use std::collections::HashMap;
use vnab_core::{
    Task,
    browse::{AnimStep, Animation, Body, Frame},
};

pub struct Play {
    pub frames: Vec<Frame>,
    pub anim: Animation,
    pub estimated: bool,
}
pub fn frame(img: RgbaImage) -> Frame {
    Frame { width: img.width(), height: img.height(), channels: 4, pixels: img.into_raw(), delay_ms: 0 }
}
impl Play {
    pub fn description(&self) -> String {
        let Some(f) = self.frames.first() else { return String::new() };
        let mut s = format!("{} × {}", f.width, f.height);
        if self.anim.steps.len() > 1 {
            s.push_str(&format!(" · {} fps{}", self.anim.ticks_per_second, if self.estimated { tr!(" (预览)", " (preview)") } else { "" }))
        }
        s
    }
    pub fn body(self) -> Body {
        if self.anim.steps.len() > 1 { Body::Animation { frames: self.frames, anim: self.anim } } else { Body::Image(self.frames) }
    }
}

pub fn texture(store: &Store, cat: &Catalog, key: &str) -> Result<RgbaImage> {
    let Asset::Texture(t, _) = cat.item(key)? else { bail!("not a texture: {key}") };
    t.rgba(&t.load(store, key)?, 0)
}
fn sprite<'a>(cat: &'a Catalog, key: &str) -> Result<(&'a str, (u32, u32))> {
    let Asset::Sprite(path, canvas) = cat.item(key)? else { bail!("not a sprite: {key}") };
    Ok((path, *canvas))
}
fn composite(store: &Store, cat: &Catalog, back: &str, front: &str) -> Result<RgbaImage> {
    let (base, canvas) = sprite(cat, back)?;
    let (face, other) = sprite(cat, front)?;
    ensure!(canvas == other, "sprite canvases differ: {base} / {face}");
    let mut b = texture(store, cat, base)?;
    let mut f = texture(store, cat, face)?;
    // Both roles use full-canvas textures. Cooked mip resolutions can differ.
    if b.dimensions() != f.dimensions() {
        let (w, h) = (b.width().max(f.width()), b.height().max(f.height()));
        ensure!(u64::from(w) * u64::from(h) <= 32_000_000);
        for img in [&mut b, &mut f] {
            ensure!(u64::from(img.width()) * u64::from(h) == u64::from(img.height()) * u64::from(w), "mismatched sprite aspect");
            if img.dimensions() != (w, h) {
                *img = imageops::resize(img, w, h, imageops::FilterType::Triangle)
            }
        }
    }
    imageops::overlay(&mut b, &f, 0, 0);
    Ok(b)
}
type Track<'a> = (Option<f64>, &'a [(String, u32)]);
fn track<'a>(cat: &'a Catalog, key: &str) -> Result<Track<'a>> {
    let Asset::Flip { fps, keys } = cat.item(key)? else { bail!("expected PaperFlipbook: {key}") };
    Ok((*fps, keys))
}
// Advance both clocks by the next boundary, not by key index. Different run lengths
// are legal; a missing tail must never wrap one role into an unrelated pose.
fn sync<'a>(a: &'a [(String, u32)], b: &'a [(String, u32)]) -> Result<Vec<(&'a str, &'a str, u32)>> {
    let (mut left, mut right) = (a.iter(), b.iter());
    let (mut x, mut y) = (left.next(), right.next());
    let (mut dx, mut dy) = (0, 0);
    let mut out = vec![];
    while let (Some((p, t)), Some((q, u))) = (x, y) {
        ensure!(*t > 0 && *u > 0);
        let n = (*t - dx).min(*u - dy);
        out.push((p.as_str(), q.as_str(), n));
        dx += n;
        dy += n;
        if dx == *t {
            x = left.next();
            dx = 0
        }
        if dy == *u {
            y = right.next();
            dy = 0
        }
    }
    ensure!(x.is_none() && y.is_none() && !out.is_empty(), "incompatible Flipbook durations");
    Ok(out)
}
pub fn pair_steps(cat: &Catalog, back: &str, front: &str) -> Result<usize> {
    let (fps, a) = track(cat, back)?;
    let (other, b) = track(cat, front)?;
    ensure!(fps == other, "different track rates");
    let steps = sync(a, b)?;
    Ok(1 + steps.windows(2).filter(|pair| pair[0].0 != pair[1].0 || pair[0].1 != pair[1].1).count())
}

fn animate<K: Eq + std::hash::Hash>(
    steps: impl IntoIterator<Item = (K, u32)>, fps: Option<f64>, first: bool, task: &Task, mut draw: impl FnMut(&K) -> Result<RgbaImage>,
) -> Result<Play> {
    let rate = fps.unwrap_or(15.0);
    let mut play =
        Play { frames: vec![], anim: Animation { audio: None, ticks_per_second: rate, looping: true, loop_from: 0, steps: vec![] }, estimated: fps.is_none() };
    let mut seen = HashMap::new();
    let mut memory = 0;
    for (k, ticks) in steps {
        task.check()?;
        let i = if let Some(&i) = seen.get(&k) {
            i
        } else {
            let mut f = frame(draw(&k)?);
            let i = play.frames.len();
            memory += f.pixels.len();
            ensure!(memory <= 256 << 20, "animation exceeds memory limit");
            f.delay_ms = (ticks as f64 * 1000.0 / rate).round() as u32;
            play.frames.push(f);
            seen.insert(k, i);
            i
        };
        if let Some(prev) = play.anim.steps.last_mut().filter(|p| p.frame == Some(i)) {
            prev.ticks += ticks
        } else {
            play.anim.steps.push(AnimStep { frame: Some(i), ticks })
        }
        if first {
            break;
        }
    }
    ensure!(!play.frames.is_empty());
    if play.anim.steps.len() == 1 {
        play.frames[0].delay_ms = 0;
    }
    Ok(play)
}
pub fn render(store: &Store, cat: &Catalog, key: &str, first: bool, task: &Task) -> Result<Play> {
    task.check()?;
    match cat.item(key)? {
        Asset::Texture(t, order) => {
            let raw = t.load(store, key)?;
            let seq = if order.is_empty() { (0..t.slices).collect() } else { order.clone() };
            animate(seq.into_iter().map(|i| (i, 1)), None, first, task, |i| t.rgba(&raw, *i))
        }
        Asset::Sprite(k, _) => animate([((), 1)], None, first, task, |_| texture(store, cat, k)),
        Asset::Flip { fps, keys } => animate(keys.iter().map(|(s, t)| (s, *t)), *fps, first, task, |s| texture(store, cat, sprite(cat, s)?.0)),
        Asset::Pair(back, front) => {
            let (fps, a) = track(cat, back)?;
            let (other, b) = track(cat, front)?;
            ensure!(fps == other, "different track rates");
            animate(sync(a, b)?.into_iter().map(|(p, q, t)| ((p, q), t)), fps, first, task, |(p, q)| composite(store, cat, p, q))
        }
        _ => bail!("not a drawable Unreal asset: {key}"),
    }
}
pub fn still(store: &Store, cat: &Catalog, key: &str, px: u32, task: &Task) -> Result<Frame> {
    if let Some(path) = cat.movie_path(key)? {
        return vnab_core::media::video_frame(&store.movie(path)?, px);
    }
    let f = if let Asset::Mouth(m) = cat.item(key)? {
        m.still(store, cat, task)?
    } else {
        render(store, cat, key, true, task)?.frames.pop().context("empty animation")?
    };
    resize(f, px)
}
pub fn resize(mut f: Frame, px: u32) -> Result<Frame> {
    if px > 0 && f.width.max(f.height) > px {
        let ratio = px as f64 / f.width.max(f.height) as f64;
        let img = RgbaImage::from_raw(f.width, f.height, f.pixels).context("invalid RGBA")?;
        f = frame(imageops::thumbnail(&img, ((f.width as f64 * ratio).round() as u32).max(1), ((f.height as f64 * ratio).round() as u32).max(1)));
    }
    Ok(f)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn independent_boundaries() -> Result<()> {
        let a = [("a".into(), 2), ("b".into(), 2)];
        let b = [("c".into(), 1), ("d".into(), 3)];
        assert_eq!(sync(&a, &b)?, [("a", "c", 1), ("a", "d", 1), ("b", "d", 2)]);
        assert!(sync(&a, &b[..1]).is_err());
        Ok(())
    }
}
