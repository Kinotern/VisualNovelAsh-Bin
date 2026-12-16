//! The two PostRender algorithms are distinct. A preview-local seed provides
//! reproducibility, not the unknown historical UnityEngine.Random stream.
use super::expression::{Arg, Call, color};
use anyhow::{Result, ensure};
pub(super) struct Noise {
    cluster: bool,
    color: [f32; 4],
    texture: String,
    texture_size: [u32; 2],
    width: f64,
    height: f64,
    random: u64,
    elapsed: f64,
    positions: Vec<[f64; 2]>,
    deadlines: Vec<f64>,
}
impl Noise {
    pub fn new(call: &Call, seed: u64) -> Result<Self> {
        let Some(Arg::Call(solid)) = call.get(0, "solid") else { anyhow::bail!("noise requires verified Solid constructor") };
        ensure!(solid.name == "Solid", "unverified noise texture constructor");
        let color = color(solid.string(0, "color")?)?;
        Self::build(call, seed, color, "runtime:white".into(), [1, 1])
    }
    pub fn with_texture(call: &Call, seed: u64, texture: String, size: [u32; 2]) -> Result<Self> {
        Self::build(call, seed, [1.; 4], texture, size)
    }
    fn build(call: &Call, seed: u64, color: [f32; 4], texture: String, texture_size: [u32; 2]) -> Result<Self> {
        let n = call.number(1, "numRects", 12.)?;
        ensure!(n.fract() == 0. && n >= 0. && n <= 256., "noise rectangle limit exceeded");
        let cluster = call.name == "RectCluster";
        let width = call.number(2, if cluster { "areaWidth" } else { "rectWidth" }, 30.)?;
        let height = call.number(3, if cluster { "areaHeight" } else { "rectHeight" }, 30.)?;
        ensure!(width.is_finite() && height.is_finite() && width >= 0. && height >= 0. && width <= 8192. && height <= 8192., "noise area out of bounds");
        let mut result = Self {
            cluster,
            color,
            texture,
            texture_size,
            width,
            height,
            random: seed,
            elapsed: 0.,
            positions: vec![[0.; 2]; n as usize],
            deadlines: vec![0.; n as usize],
        };
        for i in 0..result.positions.len() {
            result.reset(i)
        }
        Ok(result)
    }
    fn random(&mut self) -> f64 {
        self.random = self.random.wrapping_add(0x9e3779b97f4a7c15);
        let mut z = self.random;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58476d1ce4e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d049bb133111eb);
        ((z ^ (z >> 31)) >> 11) as f64 / (1u64 << 53) as f64
    }
    fn reset(&mut self, i: usize) {
        if self.cluster {
            self.positions[i] = [(self.random() - 0.5) * self.width * 2., (self.random() - 0.5) * self.height * 2.]
        } else {
            self.deadlines[i] = self.elapsed + self.random() * 0.4 + 0.1;
            self.positions[i] = [(self.random() * 40.).floor() * 32., -(self.random() * 23.).floor() * 32.]
        }
    }
    pub fn advance(&mut self, dt: f64) {
        self.elapsed += dt;
        for i in 0..self.positions.len() {
            if self.cluster || self.elapsed > self.deadlines[i] {
                self.reset(i)
            }
        }
    }
    pub fn draws(&self, origin: [f64; 2], zoom: [f64; 2]) -> Vec<vnab_core::scene::Draw> {
        let mut width = zoom[0] * 1280.;
        let mut height = zoom[1] * 720.;
        if !self.cluster {
            width = width.min(self.width);
            height = height.min(self.height)
        }
        if width <= 0. || height <= 0. {
            return vec![];
        }
        self.positions
            .iter()
            .map(|pos| vnab_core::scene::Draw {
                texture: self.texture.clone(),
                matrix: [
                    width as f32 / self.texture_size[0] as f32,
                    0.,
                    0.,
                    height as f32 / self.texture_size[1] as f32,
                    (origin[0] + pos[0]) as f32,
                    (origin[1] + pos[1]) as f32,
                ],
                color: self.color,
                mask: None,
                blend: vnab_core::scene::Blend::Over,
            })
            .collect()
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    fn call(name: &str) -> Call {
        Call {
            name: name.into(),
            args: vec![Arg::Call(Call { name: "Solid".into(), args: vec![Arg::Text("#000".into())], named: Default::default() })],
            named: Default::default(),
        }
    }
    #[test]
    fn static_holds_cluster_changes_and_seed_repeats() {
        let mut a = Noise::new(&call("RectStatic"), 1).unwrap();
        let initial = a.positions.clone();
        a.advance(0.05);
        assert_eq!(initial, a.positions);
        a.advance(0.5);
        assert_ne!(initial, a.positions);
        let mut b = Noise::new(&call("RectStatic"), 1).unwrap();
        b.advance(0.05);
        b.advance(0.5);
        assert_eq!(a.positions, b.positions);
        let mut c = Noise::new(&call("RectCluster"), 1).unwrap();
        let first = c.positions.clone();
        c.advance(1. / 60.);
        assert_ne!(first, c.positions);
    }
}
