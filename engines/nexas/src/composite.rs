use anyhow::{Context, Result, ensure};
use std::sync::Arc;
use vnab_core::browse::{Frame, LayerInfo, LayerSource, Layered};

pub struct Layer {
    pub name: String,
    pub frame: Arc<Frame>,
    pub x: i32,
    pub y: i32,
}
struct Source {
    width: u32,
    height: u32,
    layers: Vec<Layer>,
}
impl LayerSource for Source {
    fn compose(&self, visible: &[bool]) -> Result<Frame> {
        ensure!(visible.len() == self.layers.len(), "layer visibility count mismatch");
        let mut canvas = image::RgbaImage::new(self.width, self.height);
        for (layer, visible) in self.layers.iter().zip(visible).rev() {
            if !visible {
                continue;
            }
            let pixels = image::RgbaImage::from_raw(layer.frame.width, layer.frame.height, layer.frame.to_rgba()?).context("invalid layer pixels")?;
            image::imageops::overlay(&mut canvas, &pixels, i64::from(layer.x), i64::from(layer.y));
        }
        Ok(Frame { width: self.width, height: self.height, channels: 4, pixels: canvas.into_raw(), delay_ms: 0 })
    }
    fn layer(&self, index: usize) -> Result<Frame> {
        Ok(self.layers.get(index).context("invalid layer index")?.frame.as_ref().clone())
    }
}
pub fn build(width: u32, height: u32, mut layers: Vec<Layer>) -> Result<Layered> {
    ensure!(width > 0 && height > 0 && width <= 8192 && height <= 8192, "invalid composition dimensions");
    layers.reverse();
    let info = layers
        .iter()
        .map(|l| LayerInfo {
            name: l.name.clone(),
            parent: None,
            group: false,
            left: i64::from(l.x),
            top: i64::from(l.y),
            width: i64::from(l.frame.width),
            height: i64::from(l.frame.height),
            opacity: 255,
            visible: true,
            blend: "normal".into(),
            blend_title: tr!("正常", "Normal").into(),
            pixels: true,
            note: None,
            label: None,
            exclusive: false,
            placeholder: false,
            props: Vec::new(),
        })
        .collect::<Vec<_>>();
    let source = Arc::new(Source { width, height, layers });
    let composite = source.compose(&vec![true; info.len()])?;
    let out = Layered { width, height, layers: info, composite, source, export_dir: None };
    out.check()?;
    Ok(out)
}
