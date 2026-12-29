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
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Input {
    pub at: f64,
    pub choice: u32,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Request {
    pub time: f64,
    pub seed: u64,
    /// Explicit advance actions; appended for old serialized requests.
    #[serde(default)]
    pub inputs: Vec<Input>,
}
impl Request {
    pub fn check(&self) -> Result<()> {
        ensure!(self.inputs.len() <= 4096, "scene input count out of range");
        let mut previous = 0.;
        for input in &self.inputs {
            ensure!(input.at.is_finite() && input.at >= previous && input.at <= 3600., "scene input times out of order/range");
            previous = input.at;
        }
        ensure!(self.time.is_finite() && (0.0..=3600.0).contains(&self.time), "scene time out of range");
        Ok(())
    }
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Wait {
    pub at: f64,
    pub until: f64,
    pub input: usize,
    pub label: String,
    pub choices: Vec<String>,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Sample {
    pub draws: Vec<Draw>,
    /// Present the game's screen RGB, ignoring the backbuffer alpha channel.
    #[serde(default)]
    pub opaque: bool,
    #[serde(default)]
    pub wait: Option<Wait>,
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
    /// Cat’sKiss SharedGrab shader variants: capture the background once before
    /// the first grab draw, then SrcAlpha/InvSrcAlpha (including target alpha).
    GrabBurn,
    GrabDodge,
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
        if let Some(wait) = &self.wait {
            ensure!(
                wait.at.is_finite()
                    && (0.0..=3600.0).contains(&wait.at)
                    && wait.until.is_finite()
                    && wait.until >= wait.at
                    && wait.until <= 3600.
                    && wait.input <= 4096
                    && wait.label.len() <= 2048
                    && wait.choices.len() <= 32
                    && wait.choices.iter().all(|s| s.len() <= 4096),
                "invalid scene input wait"
            );
        }
        ensure!(self.draws.len() <= 4096, "scene draw count exceeds limit");
        for d in &self.draws {
            ensure!(!d.texture.is_empty() && d.texture.len() <= 4096, "invalid scene texture key");
            ensure!(d.matrix.iter().chain(&d.color).all(|n| n.is_finite()), "nonfinite scene draw");
            ensure!(d.mask.is_none() || !matches!(d.blend, Blend::GrabBurn | Blend::GrabDodge), "grab blend cannot use an unrelated mask shader");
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
#[cfg(test)]
mod wire_defaults {
    use super::*;
    #[test]
    fn appended_context_decodes_old_requests_and_samples() {
        #[derive(serde::Serialize)]
        struct OldRequest {
            time: f64,
            seed: u64,
        }
        #[derive(serde::Serialize)]
        struct OldSample {
            draws: Vec<Draw>,
        }
        let old = rmp_serde::to_vec(&OldRequest { time: 0.5, seed: 7 }).unwrap();
        let new: Request = rmp_serde::from_slice(&old).unwrap();
        assert!(new.inputs.is_empty());
        assert_eq!(new.time, 0.5);
        let old = rmp_serde::to_vec(&OldSample { draws: Vec::new() }).unwrap();
        let new: Sample = rmp_serde::from_slice(&old).unwrap();
        assert!(!new.opaque);
        assert!(new.wait.is_none());
    }
    #[test]
    fn explicit_input_times_roundtrip_and_are_bounded() {
        let request = Request { time: 1., seed: 9, inputs: vec![Input { at: 0.25, choice: 1 }, Input { at: 0.75, choice: 0 }] };
        request.check().unwrap();
        let bytes = rmp_serde::to_vec(&request).unwrap();
        let decoded: Request = rmp_serde::from_slice(&bytes).unwrap();
        assert_eq!(decoded.inputs.len(), 2);
        assert_eq!(decoded.inputs[0].choice, 1);
        assert_eq!(decoded.inputs[1].at, 0.75);
        for times in [[0.5, 0.25], [f64::NAN, 1.], [-1., 1.], [0., 3601.]] {
            let invalid = Request { inputs: times.into_iter().map(|at| Input { at, choice: 0 }).collect(), ..request.clone() };
            assert!(invalid.check().is_err());
        }
    }
}
