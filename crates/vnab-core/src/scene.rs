//! Bounded, on-demand procedural animation. No native device or plugin pointers
//! cross the wire: a source supplies immutable textures and small draw lists.
use crate::{Task, browse::Frame};
use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use std::sync::Arc;

#[derive(Clone)]
pub struct Scene {
    pub size: [u32; 2],
    pub fps: u32,
    pub source: Arc<dyn Source>,
}
pub trait Source: Send + Sync {
    /// Absolute preview time; seeking backwards and changing seed reset state.
    fn sample(&self, request: Request, task: &Task) -> Result<Sample>;
    fn texture(&self, key: &str, task: &Task) -> Result<Texture>;
}
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct Request {
    pub time: f64,
    pub seed: u64,
}
impl Request {
    pub fn check(self) -> Result<()> {
        ensure!(self.time.is_finite() && (0.0..=3600.0).contains(&self.time), "scene time out of range");
        Ok(())
    }
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Sample {
    pub draws: Vec<Draw>,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Draw {
    pub texture: String,
    /// Texture pixels -> logical top-left canvas pixels.
    pub matrix: [f32; 6],
    pub color: [f32; 4],
    pub mask: Option<Mask>,
    pub blend: Blend,
}
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub enum Blend {
    Over,
    /// SourceAlpha / One, including alpha, as used by the game material.
    Add,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Mask {
    pub texture: String,
    pub t: f32,
    pub uv: [f32; 2],
    pub invert: f32,
}
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub enum Wrap {
    Repeat,
    Clamp,
    Mirror,
    MirrorOnce,
}
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Sampling {
    pub linear: bool,
    pub wrap: [Wrap; 2],
}
impl Default for Sampling {
    fn default() -> Self {
        Self { linear: true, wrap: [Wrap::Clamp; 2] }
    }
}
pub struct Texture {
    pub frame: Frame,
    pub sampling: Sampling,
}
impl Sample {
    pub fn check(&self) -> Result<()> {
        ensure!(self.draws.len() <= 4096, "scene draw count exceeds limit");
        for d in &self.draws {
            ensure!(!d.texture.is_empty() && d.texture.len() <= 4096, "invalid scene texture key");
            ensure!(d.matrix.iter().chain(&d.color).all(|n| n.is_finite()), "nonfinite scene draw");
            if let Some(m) = &d.mask {
                ensure!(
                    !m.texture.is_empty() && m.texture.len() <= 4096 && m.t.is_finite() && m.invert.is_finite() && m.uv.iter().all(|n| n.is_finite()),
                    "invalid scene mask"
                );
            }
        }
        Ok(())
    }
}
