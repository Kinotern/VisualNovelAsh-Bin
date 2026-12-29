//! Bounded reader for Artemis IPT image composition tables. This parses only
//! literal table syntax; no Lua code is evaluated.
use anyhow::{Context, Result, ensure};
use vnab_core::{Task, browse::Frame};

use crate::lua::Value;
const MAX_PIXELS: u64 = 64 * 1024 * 1024;

fn field<'a>(v: &'a Value, k: &str) -> Option<&'a Value> {
    v.get(k)
}
/// Lua ipairs visits array rows only; named helper tables are never image layers.
fn image_entries<'a>(root: &'a Value, mode: &str) -> Result<Vec<&'a Value>> {
    ensure!(root.fields().context("IPT root must be table")?.len() <= 512, "too many IPT fields");
    let mut entries = root.positional();
    if mode == "anime_full" {
        let base = field(root, "base").context("missing base")?;
        if field(base, "max").is_some() {
            let max = num(base, "max")? as usize;
            ensure!(max > 0 && max <= 256 && max <= entries.len(), "invalid or truncated animation frame count");
            entries.truncate(max);
        }
        ensure!(!entries.is_empty(), "empty anime_full");
    }
    ensure!(entries.len() + usize::from(mode == "diff") <= 256, "too many IPT image sources");
    Ok(entries)
}
fn animation_file(value: &Value) -> Result<&str> {
    value.positional().first().and_then(|v| v.text()).context("animation frame filename missing")
}
fn num(v: &Value, k: &str) -> Result<u32> {
    let Value::Num(n) = field(v, k).with_context(|| format!("missing {k}"))? else { anyhow::bail!("{k} must be integer") };
    ensure!(n.fract() == 0.0 && *n >= 0.0 && *n <= 32768.0, "invalid {k}");
    Ok(*n as u32)
}
fn coord(v: &Value, k: &str) -> Result<i32> {
    let Value::Num(n) = field(v, k).with_context(|| format!("missing {k}"))? else { anyhow::bail!("{k} must be integer") };
    ensure!(n.fract() == 0.0 && (-32768.0..=32768.0).contains(n), "invalid {k}");
    Ok(*n as i32)
}
fn check_frame(f: &Frame) -> Result<()> {
    ensure!(f.channels == 4, "IPT images must be RGBA");
    ensure!(f.width > 0 && f.height > 0 && u64::from(f.width) * u64::from(f.height) <= MAX_PIXELS, "invalid image dimensions");
    ensure!(f.pixels.len() == f.width as usize * f.height as usize * 4, "invalid image buffer");
    Ok(())
}
fn string<'a>(v: &'a Value, k: &str) -> Result<&'a str> {
    let Value::Str(s) = field(v, k).with_context(|| format!("missing {k}"))? else { anyhow::bail!("{k} must be string") };
    Ok(s)
}
pub(crate) fn blit(dst: &mut Frame, src: &Frame, x: i32, y: i32) {
    for sy in 0..src.height {
        for sx in 0..src.width {
            let dx = x + sx as i32;
            let dy = y + sy as i32;
            if dx < 0 || dy < 0 || dx >= dst.width as i32 || dy >= dst.height as i32 {
                continue;
            }
            let a = ((sy * src.width + sx) * 4) as usize;
            let b = ((dy as u32 * dst.width + dx as u32) * 4) as usize;
            let sa = u32::from(src.pixels[a + 3]);
            let da = u32::from(dst.pixels[b + 3]);
            let inv = 255 - sa;
            let alpha = sa * 255 + da * inv;
            for c in 0..3 {
                let color = u32::from(src.pixels[a + c]) * sa * 255 + u32::from(dst.pixels[b + c]) * da * inv + alpha / 2;
                dst.pixels[b + c] = color.checked_div(alpha).unwrap_or(0) as u8;
            }
            dst.pixels[b + 3] = ((alpha + 127) / 255) as u8;
        }
    }
}
/// Resolve each declared relative logical filename through the caller catalog.
pub fn render(_name: &str, bytes: &[u8], resolve: &mut dyn FnMut(&str) -> Result<Frame>, task: &Task) -> Result<Vec<Frame>> {
    let root = parse_root(bytes)?;
    let mode = string(&root, "mode")?;
    let base = field(&root, "base").context("missing base")?;
    let (bw, bh) = (num(base, "w")?, num(base, "h")?);
    ensure!(bw > 0 && bh > 0 && u64::from(bw) * u64::from(bh) <= MAX_PIXELS, "invalid IPT canvas size");
    let entries = image_entries(&root, mode)?;
    let mut frames = Vec::new();
    if mode == "diff" || mode == "cut" {
        let mut canvas = if mode == "diff" {
            let file = base.positional().first().and_then(|v| v.text()).context("diff base filename missing")?;
            let mut f = resolve(file)?;
            check_frame(&f)?;
            for pixel in f.pixels.as_chunks_mut::<4>().0 {
                if pixel[3] == 0 {
                    pixel[..3].fill(0);
                }
            }
            f
        } else {
            Frame { width: bw, height: bh, channels: 4, pixels: vec![0; bw as usize * bh as usize * 4], delay_ms: 0 }
        };
        let (mut left, mut top) = (0i64, 0i64);
        for item in entries {
            task.check()?;
            let source = resolve(string(item, "file")?)?;
            check_frame(&source)?;
            let (x, y) = (i64::from(coord(item, "x")?), i64::from(coord(item, "y")?));
            let (x0, y0) = (left.min(x), top.min(y));
            let (x1, y1) =
                ((left + i64::from(canvas.width)).max(x + i64::from(source.width)), (top + i64::from(canvas.height)).max(y + i64::from(source.height)));
            ensure!((x1 - x0) * (y1 - y0) <= MAX_PIXELS as i64, "IPT canvas exceeds limit");
            if x0 != left || y0 != top || x1 - left != i64::from(canvas.width) || y1 - top != i64::from(canvas.height) {
                let mut expanded = Frame {
                    width: (x1 - x0) as u32,
                    height: (y1 - y0) as u32,
                    channels: 4,
                    pixels: vec![0; ((x1 - x0) * (y1 - y0) * 4) as usize],
                    delay_ms: 0,
                };
                let dx = (left - x0) as usize;
                let dy = (top - y0) as usize;
                for row in 0..canvas.height as usize {
                    let src = row * canvas.width as usize * 4;
                    let dst = ((row + dy) * expanded.width as usize + dx) * 4;
                    expanded.pixels[dst..dst + canvas.width as usize * 4].copy_from_slice(&canvas.pixels[src..src + canvas.width as usize * 4]);
                }
                canvas = expanded;
                left = x0;
                top = y0;
            }
            blit(&mut canvas, &source, (x - left) as i32, (y - top) as i32);
        }
        frames.push(canvas);
    } else if mode == "anime_full" {
        let Some(Value::Num(delay)) = field(base, "time") else { anyhow::bail!("missing animation time") };
        ensure!(*delay >= 1.0 && *delay <= 60000.0, "invalid animation time");
        let mut total = 0usize;
        for item in entries {
            task.check()?;
            let mut f = resolve(animation_file(item)?)?;
            check_frame(&f)?;
            total = total.checked_add(f.pixels.len()).context("animation size overflow")?;
            ensure!(total <= 256 << 20, "animation exceeds memory limit");
            f.delay_ms = (((frames.len() + 1) as f64 * delay).round() - (frames.len() as f64 * delay).round()) as u32;
            frames.push(f);
        }
        ensure!(!frames.is_empty(), "empty anime_full");
    } else {
        anyhow::bail!("unsupported IPT mode: {mode}");
    }
    Ok(frames)
}

fn parse_root(bytes: &[u8]) -> Result<Value> {
    let text = std::str::from_utf8(bytes)?.trim_start_matches('\u{feff}');
    crate::lua::document(text, "ipt")
}

pub struct AnimationSpec {
    pub files: Vec<String>,
    pub delay: f64,
    pub looping: bool,
}
pub fn animation_spec(bytes: &[u8]) -> Result<Option<AnimationSpec>> {
    let root = parse_root(bytes)?;
    if string(&root, "mode")? != "anime_full" {
        return Ok(None);
    }
    let base = field(&root, "base").context("missing animation base")?;
    let Some(Value::Num(delay)) = field(base, "time") else { anyhow::bail!("missing animation time") };
    ensure!(*delay >= 1. && *delay <= 60000., "invalid animation time");
    let looping = match field(base, "loop").map(Value::int) {
        None | Some(Some(-1)) => true,
        Some(Some(0)) => false,
        _ => anyhow::bail!("unsupported animation loop count"),
    };
    let files = image_entries(&root, "anime_full")?.into_iter().map(|v| animation_file(v).map(str::to_owned)).collect::<Result<Vec<_>>>()?;
    Ok(Some(AnimationSpec { files, delay: *delay, looping }))
}
/// Image references only; caller checks existence without decoding pixels.
pub fn sources(bytes: &[u8]) -> Result<Vec<String>> {
    let root = parse_root(bytes)?;
    let mode = string(&root, "mode")?;
    let mut refs = Vec::new();
    if mode == "diff" {
        refs.push(root.get("base").and_then(|b| b.positional().first().and_then(|v| v.text())).context("diff base filename missing")?.to_owned());
    }
    for value in image_entries(&root, mode)? {
        if mode == "anime_full" {
            refs.push(animation_file(value)?.to_owned());
        } else {
            refs.push(string(value, "file")?.to_owned());
        }
    }
    ensure!(matches!(mode, "diff" | "cut" | "anime_full") && refs.len() <= 256, "unsupported image composition");
    Ok(refs)
}
/// Return true only for recognized image composition IPT tables.
pub fn is_image(bytes: &[u8]) -> bool {
    parse_root(bytes).ok().and_then(|v| string(&v, "mode").ok().map(str::to_owned)).is_some_and(|m| matches!(m.as_str(), "diff" | "cut" | "anime_full"))
}

#[cfg(test)]
mod tests {
    use super::*;
    fn frame(w: u32, h: u32, p: [u8; 4]) -> Frame {
        Frame { width: w, height: h, channels: 4, pixels: p.repeat((w * h) as usize), delay_ms: 0 }
    }
    fn render_text(s: &str, map: &[(&str, Frame)]) -> Result<Vec<Frame>> {
        render("x", s.as_bytes(), &mut |n| map.iter().find(|(k, _)| *k == n).map(|(_, v)| v.clone()).context("missing fixture"), &Task::silent())
    }
    #[test]
    fn diff_calls_are_isolated_and_alpha_composites() {
        let base = frame(1, 1, [0, 0, 255, 255]);
        let overlay = frame(1, 1, [255, 0, 0, 128]);
        let s = "ipt={mode='diff',base={'bg',w=1,h=1}, {file='o',x=0,y=0}}";
        let a = render_text(s, &[("bg", base.clone()), ("o", overlay.clone())]).unwrap();
        let b = render_text(s, &[("bg", base), ("o", overlay)]).unwrap();
        assert_eq!(a[0].pixels, b[0].pixels);
        assert_eq!(&a[0].pixels[..], [128, 0, 127, 255]);
    }
    #[test]
    fn cut_uses_declared_coordinates() {
        let s = "ipt={mode='cut',base={w=3,h=2}, {file='p',x=1,y=1}}";
        let out = render_text(s, &[("p", frame(1, 1, [1, 2, 3, 255]))]).unwrap();
        assert_eq!(&out[0].pixels[16..20], [1, 2, 3, 255]);
    }
    #[test]
    fn fractional_animation_time_does_not_accumulate_rounding_error() {
        let s = "ipt={mode='anime_full',base={w=1,h=1,time=62.5},{'a'},{'a'},{'a'},{'a'}}";
        let out = render_text(s, &[("a", frame(1, 1, [1, 2, 3, 255]))]).unwrap();
        assert_eq!(out.iter().map(|f| f.delay_ms).collect::<Vec<_>>(), [63, 62, 63, 62]);
        assert_eq!(out.iter().map(|f| f.delay_ms).sum::<u32>(), 250);
    }
    #[test]
    fn diff_uses_actual_source_bounds_instead_of_layout_metadata() {
        let s = "ipt={mode='diff',base={'b',w=2000,h=1000},{file='p',x=-1,y=0}}";
        let out = render_text(s, &[("b", frame(2, 1, [1, 2, 3, 255])), ("p", frame(1, 1, [4, 5, 6, 255]))]).unwrap();
        assert_eq!((out[0].width, out[0].height), (3, 1));
        assert_eq!(&out[0].pixels[..8], &[4, 5, 6, 255, 1, 2, 3, 255]);
    }
    #[test]
    fn named_metadata_is_not_an_image_layer() {
        let s = "ipt={mode='cut',base={w=1,h=1},helper={file='not-an-image',x=0,y=0},{file='p',x=0,y=0}}";
        assert_eq!(sources(s.as_bytes()).unwrap(), ["p"]);
        let out = render_text(s, &[("p", frame(1, 1, [1, 2, 3, 255]))]).unwrap();
        assert_eq!(out[0].pixels, [1, 2, 3, 255]);
    }
    #[test]
    fn duplicate_fields_follow_lua_last_assignment() {
        let s = "ipt={mode='cut',mode='diff',base={'b',w=1,h=1},{file='unused',file='p',x=0,y=0}}";
        assert_eq!(sources(s.as_bytes()).unwrap(), ["b", "p"]);
        let out = render_text(s, &[("b", frame(1, 1, [0, 0, 255, 255])), ("p", frame(1, 1, [255, 0, 0, 128]))]).unwrap();
        assert_eq!(out[0].pixels, [128, 0, 127, 255]);
    }
    #[test]
    fn animation_file_is_first_positional_value_and_respects_max() {
        let s = "ipt={mode='anime_full',base={w=1,h=1,time=20,max=1},{note='not-a-file','p'},{'past-max'}}";
        assert_eq!(sources(s.as_bytes()).unwrap(), ["p"]);
        let out = render_text(s, &[("p", frame(1, 1, [1, 2, 3, 255]))]).unwrap();
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].pixels, [1, 2, 3, 255]);
        assert_eq!(out[0].delay_ms, 20);
    }
    #[test]
    fn malformed_or_truncated_animation_never_silently_drops_frames() {
        for s in ["ipt={mode='anime_full',base={w=1,h=1,time=20},{42},{'p'}}", "ipt={mode='anime_full',base={w=1,h=1,time=20,max=2},{'p'}}"] {
            assert!(sources(s.as_bytes()).is_err());
            assert!(render_text(s, &[("p", frame(1, 1, [1, 2, 3, 255]))]).is_err());
        }
    }
    #[test]
    fn transparent_pixels_do_not_bleed_hidden_rgb() {
        let s = "ipt={mode='diff',base={'b',w=1,h=1},{file='p',x=0,y=0}}";
        let out = render_text(s, &[("b", frame(1, 1, [0, 0, 255, 0])), ("p", frame(1, 1, [255, 0, 0, 0]))]).unwrap();
        assert_eq!(out[0].pixels, [0, 0, 0, 0]);
        let out = render_text(s, &[("b", frame(1, 1, [0, 0, 255, 0])), ("p", frame(1, 1, [255, 0, 0, 128]))]).unwrap();
        assert_eq!(out[0].pixels, [255, 0, 0, 128]);
    }
    #[test]
    fn sequential_composition_preserves_origin_across_canvas_growth() {
        let s = "ipt={mode='diff',base={'b',w=1,h=1},{file='l',x=-1,y=0},{file='r',x=2,y=1},{file='p',x=0,y=0}}";
        let out = render_text(
            s,
            &[
                ("b", frame(1, 1, [0, 0, 255, 255])),
                ("l", frame(1, 1, [255, 0, 0, 255])),
                ("r", frame(1, 1, [0, 255, 0, 255])),
                ("p", frame(1, 1, [255, 0, 0, 128])),
            ],
        )
        .unwrap();
        assert_eq!((out[0].width, out[0].height), (4, 2));
        assert_eq!(&out[0].pixels[..8], &[255, 0, 0, 255, 128, 0, 127, 255]);
        assert_eq!(&out[0].pixels[28..32], &[0, 255, 0, 255]);
    }
    #[test]
    fn rejects_code_and_bad_frame() {
        assert!(render_text("graph_ipt={mode='diff'}", &[]).is_err());
        assert!(render_text("ipt={mode='diff',base={'bg',w=1,h=1}}; os.execute('bad')", &[("bg", frame(1, 1, [0; 4]))]).is_err());
        let bad = Frame { channels: 3, ..frame(1, 1, [0; 4]) };
        assert!(render_text("ipt={mode='cut',base={w=1,h=1},{file='p',x=0,y=0}}", &[("p", bad)]).is_err());
    }
}
