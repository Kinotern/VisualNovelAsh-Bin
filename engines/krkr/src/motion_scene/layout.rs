//! KAGEX镜头状态：按槽位替换图像、继承相机；不展开互斥表情。
use super::number;
use crate::{
    game::Game,
    motion_catalog::{MemberRef, member_ref, read_text},
};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct Placement {
    pub x: f64,
    pub y: f64,
    pub z: f64,
    pub rotate: f64,
    pub zoom: [f64; 2],
    pub order: f64,
    pub opacity: f64,
}
impl Default for Placement {
    fn default() -> Self {
        Self { x: 0.0, y: 0.0, z: 0.0, rotate: 0.0, zoom: [100.0; 2], order: 0.0, opacity: 255.0 }
    }
}
impl Placement {
    fn set(&mut self, key: &str, value: f64) {
        match key {
            "xpos" => self.x = value,
            "ypos" => self.y = value,
            "zpos" => self.z = value,
            "rotate" => self.rotate = value,
            "zoom" => self.zoom = [value; 2],
            "zoomx" => self.zoom[0] = value,
            "zoomy" => self.zoom[1] = value,
            "order" => self.order = value,
            "opacity" => self.opacity = value,
            _ => {}
        }
    }
    pub fn update(&mut self, args: &[(&str, &str)], problems: &mut Vec<String>) {
        for &(key, text) in args {
            if !matches!(key, "xpos" | "ypos" | "zpos" | "rotate" | "zoom" | "zoomx" | "zoomy" | "order" | "opacity") {
                continue;
            }
            match number::parse(text) {
                Some(n) => self.set(key, n),
                None => problems.push(format!("{key}={text}")),
            }
        }
    }
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct Camera {
    pub x: f64,
    pub y: f64,
    pub z: f64,
    pub zoom: f64,
    pub rotate: f64,
    pub origin: [f64; 2],
    pub shift: [f64; 2],
    pub axis_zoom: [f64; 2],
    pub zoom_center: [f64; 2],
}
impl Default for Camera {
    fn default() -> Self {
        Self { x: 0.0, y: 0.0, z: 0.0, zoom: 100.0, rotate: 0.0, origin: [0.0; 2], shift: [0.0; 2], axis_zoom: [100.0; 2], zoom_center: [0.0; 2] }
    }
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct ImageLayer {
    pub source: MemberRef,
    pub placement: Placement,
    pub modes: super::profile::Modes,
}
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub(crate) struct Layout {
    pub camera: Camera,
    pub actors: BTreeMap<String, Placement>,
    pub images: BTreeMap<String, ImageLayer>,
    pub problems: Vec<String>,
    pub modes: BTreeMap<String, super::profile::Modes>,
}
impl Layout {
    pub fn clear(&mut self) {
        self.actors.clear();
        self.images.clear();
        self.problems.clear();
    }
    pub fn env(&mut self, args: &[(&str, &str)]) {
        for &(key, text) in args {
            let target = match key {
                "camerax" => &mut self.camera.x,
                "cameray" => &mut self.camera.y,
                "cameraz" => &mut self.camera.z,
                "camerazoom" => &mut self.camera.zoom,
                "camerarotate" => &mut self.camera.rotate,
                "cameraox" => &mut self.camera.origin[0],
                "cameraoy" => &mut self.camera.origin[1],
                "shiftx" => &mut self.camera.shift[0],
                "shifty" => &mut self.camera.shift[1],
                "zoomx" => &mut self.camera.axis_zoom[0],
                "zoomy" => &mut self.camera.axis_zoom[1],
                "zcenterx" => &mut self.camera.zoom_center[0],
                "zcentery" => &mut self.camera.zoom_center[1],
                _ => continue,
            };
            if let Some(n) = number::parse(text) {
                *target = n;
            } else {
                self.problems.push(format!("ENV {key}={text}"));
            }
        }
    }
    fn load_modes(&mut self, game: &Game) {
        if self.modes.is_empty() {
            match super::profile::load(game) {
                Ok(m) => self.modes = m,
                Err(e) => {
                    self.problems.push(format!("scene classes: {e:#}"));
                    self.modes.insert("*invalid".into(), super::profile::Modes::default());
                }
            }
        }
    }
    pub fn actor(&mut self, game: &Game, name: &str, args: &[(&str, &str)]) {
        self.load_modes(game);
        self.actors.entry(name.into()).or_default().update(args, &mut self.problems);
    }
    pub fn image(&mut self, game: &Game, slot: &str, args: &[(&str, &str)]) {
        self.load_modes(game);
        let get = |key| args.iter().find(|(k, _)| *k == key).map(|(_, v)| *v);
        if get("delete").is_some() || get("file") == Some("") {
            self.images.remove(slot);
            return;
        }
        let file = if let Some(file) = get("file") {
            Some(Ok(file.to_owned()))
        } else {
            get("stage").map(|stage| stage_file(game, stage, get("stime").unwrap_or("昼")))
        };
        if let Some(file) = file {
            match file.and_then(|name| find_image(game, &name)) {
                Ok(source) => {
                    let mut placement = Placement::default();
                    if slot == "bg" {
                        placement.z = 30.0;
                    }
                    self.images.insert(slot.into(), ImageLayer { source, placement, modes: self.modes.get(slot).copied().unwrap_or_default() });
                }
                Err(e) => self.problems.push(format!("{slot}: {e:#}")),
            }
        }
        if let Some(layer) = self.images.get_mut(slot) {
            layer.placement.update(args, &mut self.problems);
        }
    }
}
fn find_image(game: &Game, name: &str) -> Result<MemberRef> {
    let at = crate::compose::find_image(game, name)?.with_context(|| format!("missing scene image {name}"))?;
    Ok(member_ref(game, at.0, at.1))
}
fn stage_file(game: &Game, stage: &str, time: &str) -> Result<String> {
    let (a, i) = game.find("base.stage").context("missing base.stage")?;
    let table = crate::tjs::parser::expression(&read_text(game, a, i, "base.stage")?)?;
    let get = super::profile::field;
    let text = super::profile::string;
    let image =
        get(&table, "stages").and_then(|v| get(v, stage)).and_then(|v| get(v, "image")).and_then(text).with_context(|| format!("unknown stage {stage}"))?;
    let times = get(&table, "times").context("stage times missing")?;
    let info = get(times, time).with_context(|| format!("unknown stage time {time}"))?;
    let prefix = get(info, "label").or_else(|| get(info, "prefix")).and_then(text).context("stage time prefix missing")?;
    Ok(image.replace("TIME", prefix))
}
pub(crate) fn canvas(game: &Game) -> Result<[u32; 2]> {
    let (a, i) = game.find("Config.tjs").context("missing scene canvas configuration")?;
    let text = read_text(game, a, i, "Config.tjs")?;
    let dimension = |key| -> Result<u32> {
        let value = text
            .lines()
            .filter_map(|line| {
                let line = line.trim().trim_start_matches(';').trim();
                let rest = line.strip_prefix(key)?.trim_start().strip_prefix('=')?;
                rest.split_once(';').map(|(v, _)| v.trim())
            })
            .last()
            .with_context(|| format!("missing {key}"))?;
        Ok(value.parse()?)
    };
    let size = [dimension("scWidth")?, dimension("scHeight")?];
    ensure!(size.into_iter().all(|v| v > 0 && v <= 8192), "invalid scene canvas {size:?}");
    Ok(size)
}
