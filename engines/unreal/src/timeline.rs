//! Cooked UE 5.8 MovieScene records used by the two Bacchus sequences.
//! All evaluation uses scene ticks, not the channel's authoring rate.
use crate::{
    placement::fields,
    read::{Reader, bytes, u},
    zen::{Export, Package},
};
use anyhow::{Context, Result, bail, ensure};
use std::ops::Range;

pub fn script(d: &[u8]) -> Result<String> {
    let mut r = Reader(d);
    match r.take(2)? {
        [1, 9] => (),
        [0, 11] => {
            ensure!(r.take(10)? == [0, 0, 0, 0, 0, 1, 0, 0, 0, 0]);
            r.string()?;
            r.string()?;
        }
        _ => bail!("unknown CBS layout"),
    }
    r.string()
}

struct Key {
    tick: i32,
    value: f64,
    arrive: f64,
    leave: f64,
    mode: u8,
}
pub struct Channel {
    keys: Vec<Key>,
    default: f64,
}
fn scalar(r: &mut Reader, width: usize) -> Result<f64> {
    let v = if width == 8 { f64::from_bits(r.int(8)? as u64) } else { f32::from_bits(r.next()? as u32) as f64 };
    ensure!(v.is_finite() && v.abs() < 1e10, "invalid curve value");
    Ok(v)
}
impl Channel {
    fn parse(r: &mut Reader) -> Result<Self> {
        ensure!(r.take(2)? == [4, 4] && r.next()? == 4, "channel header");
        let n = r.count(4096)?;
        let times = r.take(4 * n)?;
        let stride = r.next()?;
        ensure!(matches!(stride, 28 | 32) && r.next()? == n, "channel values");
        let width = stride - 24;
        let mut keys = Vec::with_capacity(n);
        for raw in times.as_chunks::<4>().0 {
            let tick = i32::from_le_bytes(*raw);
            ensure!(keys.last().is_none_or(|k: &Key| k.tick < tick), "unordered keys");
            let value = scalar(r, width)?;
            let arrive = scalar(r, 4)?;
            let leave = scalar(r, 4)?;
            r.take(8)?;
            ensure!(r.next()? == 0, "weighted curve");
            let mode = r.take(4)?[0];
            ensure!(mode <= 2, "unsupported interpolation");
            keys.push(Key { tick, value, arrive, leave, mode });
        }
        let default = scalar(r, width)?;
        let set = r.next()?;
        ensure!(set <= 1 && (n != 0 || set != 0), "empty channel");
        ensure!(r.next()? > 0 && r.next()? == 1 && r.next()? == 0, "channel rate");
        Ok(Self { keys, default })
    }
    pub fn at(&self, t: i32) -> f64 {
        let i = self.keys.partition_point(|k| k.tick <= t);
        if i == 0 {
            return self.keys.first().map_or(self.default, |k| k.value);
        }
        let a = &self.keys[i - 1];
        let Some(b) = self.keys.get(i) else { return a.value };
        let dt = f64::from(b.tick) - f64::from(a.tick);
        let x = (f64::from(t) - f64::from(a.tick)) / dt;
        match a.mode {
            0 => a.value + (b.value - a.value) * x,
            1 => a.value,
            _ => a.value + (b.value - a.value) * x * x * (3. - 2. * x) + dt * x * (1. - x) * ((1. - x) * a.leave - x * b.arrive),
        }
    }
    pub fn single(d: &[u8]) -> Result<Self> {
        let mut r = Reader(d);
        fields(&mut r)?;
        Self::parse(&mut r)
    }
}
pub struct Pose([Channel; 9]);
impl Pose {
    pub fn parse(d: &[u8]) -> Result<Self> {
        let mut r = Reader(d);
        if fields(&mut r)?[0] {
            ensure!(r.take(6)? == [0, 3, 7, 0, 0, 0]);
        }
        let v = (0..9).map(|_| Channel::parse(&mut r)).collect::<Result<Vec<_>>>()?;
        Ok(Self(v.try_into().ok().context("transform")?))
    }
    pub fn at(&self, t: i32) -> [f64; 9] {
        self.0.each_ref().map(|c| c.at(t))
    }
}

pub fn range(d: &[u8], p: usize) -> Result<Range<i32>> {
    let b = bytes(d, p, 10)?;
    ensure!(b[0] == 1 && b[5] == 0);
    let start = u(b, 1)? as i32;
    let end = u(b, 6)? as i32;
    ensure!(start >= 0 && start < end);
    Ok(start..end)
}
pub struct Scene<'a> {
    pub data: &'a [u8],
    pub pkg: &'a Package<'a>,
    pub movie: &'a [u8],
    pub end: i32,
    pub rate: i32,
    pub fps: i32,
    pub poster: Option<i32>,
}
impl<'a> Scene<'a> {
    pub fn new(pkg: &'a Package, x: &'a [u8]) -> Result<Self> {
        ensure!(pkg.has("LevelSequence") && pkg.exports.len() <= 1024);
        let movie = pkg.export("MovieScene")?.data(x)?;
        ensure!((42..=65536).contains(&movie.len()));
        let b = &movie[movie.len() - 42..];
        let r = range(b, 0)?;
        ensure!(r.start == 0 && b[10..12] == [0, 3] && b[16..18] == [0, 3], "playback range");
        let rate = u(b, 12)? as i32;
        let fps = u(b, 18)? as i32;
        ensure!(rate == 24000 && matches!(fps, 30 | 60) && r.end <= rate * 12);
        Ok(Self { pkg, data: x, movie, end: r.end, rate, fps, poster: None })
    }
    pub fn section(&self, name: &str) -> Result<&'a [u8]> {
        let mut it = self.pkg.exports.iter().filter(|e| e.class == name);
        let d = it.next().with_context(|| name.to_owned())?.data(self.data)?;
        ensure!(it.next().is_none(), "multiple {name}");
        Ok(d)
    }
    // Find the possessable GUID before the binding array, then follow its
    // track export indices. Export order is not the left/center/right order.
    pub fn tracks(&self, name: &str) -> Result<(&[u8], Vec<usize>)> {
        let d = self.movie;
        let i = d.windows(name.len() + 1).position(|s| s.ends_with(&[0]) && s.starts_with(name.as_bytes())).context("possessable")?;
        ensure!(i >= 20 && u(d, i - 4)? == name.len() + 1);
        let id = &d[i - 20..i - 4];
        let b = d.windows(20).position(|s| s[..4] == [0, 2, 1, 5] && &s[4..] == id).context("binding GUID")?;
        let mut r = Reader(&d[b + 20..]);
        let mut tracks = vec![];
        for _ in 0..r.count(32)? {
            tracks.push(r.count(self.pkg.exports.len())?.checked_sub(1).context("track index")?);
        }
        ensure!(r.next()? == 0);
        Ok((id, tracks))
    }
    pub fn child(&self, tracks: &[usize], class: &str) -> Result<&Export> {
        let mut matches = self.pkg.exports.iter().filter(|e| tracks.contains(&e.outer) && e.class == class);
        let e = matches.next().with_context(|| class.to_owned())?;
        ensure!(matches.next().is_none(), "multiple {class}");
        Ok(e)
    }
    pub fn property(&self, tracks: &[usize], prop: &str) -> Result<Channel> {
        for &idx in tracks {
            let track = self.pkg.exports.get(idx).context("property track")?;
            let class = match track.class.as_str() {
                "MovieSceneDoubleTrack" => "MovieSceneDoubleSection",
                "MovieSceneFloatTrack" => "MovieSceneFloatSection",
                _ => continue,
            };
            let d = track.data(self.data)?;
            if self.pkg.names.get(u(d, 8)?).is_some_and(|s| s == prop) {
                let e = self.child(&[idx], class)?;
                ensure!(u(d, 29)?.checked_sub(1).and_then(|i| self.pkg.exports.get(i)).is_some_and(|s| std::ptr::eq(s, e)));
                return Channel::single(e.data(self.data)?);
            }
        }
        bail!("missing {prop}")
    }
    pub fn events(&self) -> Result<Vec<(i32, String)>> {
        let mut r = Reader(self.section("MovieSceneEventTriggerSection")?);
        fields(&mut r)?;
        ensure!(r.take(2)? == [0, 5]);
        let n = r.count(256)?;
        let times = r.take(4 * n)?;
        ensure!(r.next()? == n);
        let mut out = vec![];
        for time in times.as_chunks::<4>().0 {
            let tick = i32::from_le_bytes(*time);
            ensure!((0..self.end).contains(&tick) && r.take(4)? == [0, 3, 0, 5]);
            let idx = r.next()?.checked_sub(1).context("event index")?;
            r.take(8)?;
            let f = self.pkg.exports.get(idx).context("trigger target")?;
            let d = f.data(self.data)?;
            ensure!(f.class == "Function" && d.get(26) == Some(&0x45), "director function");
            out.push((tick, self.pkg.names.get(u(d, 27)?).context("callback")?.clone()));
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn stage_hermite_and_seek() {
        let key = |tick, value| Key { tick, value, arrive: 0., leave: 0., mode: 2 };
        let mut curve = Channel { default: 9., keys: vec![key(10, 1.), key(20, 2.)] };
        assert_eq!(curve.at(25), 2.);
        assert_eq!(curve.at(-2), 1.);
        assert_eq!(curve.at(15), 1.5);
        curve.keys[0].leave = 0.2;
        assert_eq!(curve.at(15), 1.75);
        curve.keys[0].mode = 1;
        assert_eq!(curve.at(19), 1.);
        assert_eq!(curve.at(20), 2.);
    }
    #[test]
    fn stage_rejects_truncation() {
        assert!(Channel::parse(&mut Reader(&[4, 4, 4, 0, 0, 0, 1, 0, 0, 0])).is_err());
        assert!(script(&[1, 9, 2, 0, 0, 0, 65]).is_err());
        assert!(range(&[1, 2, 0, 0, 0, 0, 2, 0, 0, 0], 0).is_err());
    }
}
