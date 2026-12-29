//! Cooked render sections + UV0 base colour. No shader execution.
use crate::{game::Store, read::u, texture::Texture, zen::Package};
use anyhow::{Context, Result, ensure};
use std::collections::HashMap;
use vnab_core::{
    Task,
    browse::mesh::{Albedo, Mesh, Section},
};

pub struct Slot {
    pub end: u32,
    index: usize,
    material: Option<String>,
}
pub fn sections(pkg: &Package, d: &[u8], start: usize, faces: usize) -> Result<Vec<Slot>> {
    // FStaticMeshSection: material index, first index, triangle count,
    // min/max vertex, five cooked flags. Section and slot counts may differ.
    let pos = (1..=256)
        .find_map(|n| {
            let i = start.checked_sub(80 + 40 * n)?;
            (d.get(i..i + 2)? == [5, 8] && u(d, i + 2).ok()? == n).then_some((i + 6, n))
        })
        .context("LOD section table")?;
    let (mut at, n) = pos;
    let mut slots = Vec::new();
    let mut end = 0;
    // Cooked material list at the end of this version's StaticMesh export.
    let (base, materials) = (1..=256)
        .find_map(|n| {
            let i = d.len().checked_sub(n * 40 + 4)?;
            (u(d, i).ok()? == n
                && (0..n).all(|j| {
                    let v = u(d, i + 4 + j * 40).unwrap_or(0) as i32;
                    v <= 0
                }))
            .then_some((i + 4, n))
        })
        .context("material slots")?;
    for _ in 0..n {
        let index = u(d, at)?;
        let first = u(d, at + 4)?;
        let count = u(d, at + 8)?;
        ensure!(first == end * 3 && count <= faces - end && index < materials, "invalid section range");
        end += count;
        if count > 0 {
            let material = pkg.reference(u(d, base + index * 40)? as i32).ok().map(str::to_owned);
            slots.push(Slot { end: end as u32, index, material });
        }
        at += 40;
    }
    ensure!(end == faces);
    Ok(slots)
}

#[derive(Default)]
pub struct Palette {
    surfaces: crate::surface::Surfaces,
    pub textures: Vec<Albedo>,
    loaded: HashMap<String, Option<u32>>,
    bindings: HashMap<String, Option<String>>,
    used: usize,
    pub errors: Vec<String>,
}

fn color_key(store: &Store, mat: &str, depth: u8) -> Result<Option<String>> {
    if depth >= 6 || !store.files.contains_key(mat) {
        return Ok(None);
    }
    let data = store.get(mat, 16 << 20)?;
    let p = Package::parse(&data, &store.classes)?;
    let instance = p.export("MaterialInstanceConstant").ok();
    if let Some(e) = instance {
        let d = e.data(&data)?;
        // FTextureParameterValue: nested parameter info, FName, association,
        // index, then the package reference. Ignore mask/normal/ORM inputs.
        for (at, w) in d.windows(21).enumerate() {
            if w[..4] != [0, 7, 0, 7] || w[12..17] != [2, 255, 255, 255, 255] {
                continue;
            }
            let Some(name) = p.names.get(u(d, at + 4)?) else { continue };
            if matches!(name.as_str(), "Color Map" | "Base Texture" | "BaseColor" | "Base Color" | "Albedo" | "Diffuse" | "Diffuse Texture") {
                let id = u(d, at + 17)? as i32;
                if id >= 0 {
                    continue;
                }
                let Ok(key) = p.reference(id) else { continue };
                if is_texture(store, key)? {
                    return Ok(Some(key.into()));
                }
            }
        }
    }
    // Bare cooked materials can have a single explicit albedo dependency.
    // A material named M_*_BASE is not a colour texture.
    let mut direct = p.imports.iter().filter(|s| {
        let Some(stem) = s.strip_suffix(".uasset") else { return false };
        let stem = stem.to_ascii_lowercase();
        ["_basecolor", "_diffuse", "_albedo", "_c", "_d", "_base"].iter().any(|suffix| stem.ends_with(suffix))
    });
    if let Some(key) = direct.next()
        && direct.next().is_none()
        && is_texture(store, key)?
    {
        return Ok(Some(key.clone()));
    }
    if instance.is_some() {
        let mut parents = p.imports.iter().filter(|name| name.rsplit('/').next().is_some_and(|s| s.starts_with("MI_") || s.starts_with("M_")));
        if let Some(parent) = parents.next()
            && parents.next().is_none()
        {
            return color_key(store, parent, depth + 1);
        }
    }
    Ok(None)
}
fn is_texture(store: &Store, key: &str) -> Result<bool> {
    if !store.files.contains_key(key) {
        return Ok(false);
    }
    let mut head = store.get(key, 8192)?;
    let len = u(&head, 4)?;
    if len > head.len() {
        ensure!(len <= 1 << 20, "texture package header");
        head = store.get(key, len)?;
    }
    Ok(Package::parse(&head, &store.classes)?.has("Texture2D"))
}
fn load(store: &Store, key: &str, limit: u32, remaining: usize) -> Result<Albedo> {
    let raw = store.get(key, 1 << 20)?;
    let pkg = Package::parse(&raw, &store.classes)?;
    ensure!(pkg.has("Texture2D"));
    let t = Texture::parse(&pkg, &raw)?;
    ensure!(t.slices == 1);
    let image = t.rgba(&t.load(store, key)?, 0)?;
    let (w, h) = image.dimensions();
    let scale = w.max(h).div_ceil(limit).max(1);
    let (width, height) = ((w / scale).max(1), (h / scale).max(1));
    ensure!((width * height * 4) as usize <= remaining, "texture memory budget");
    let small = if scale == 1 { image } else { image::imageops::thumbnail(&image, width, height) };
    Ok(Albedo { name: key.into(), width, height, rgba: small.into_raw() })
}
impl Palette {
    fn bind(&mut self, store: &Store, mat: &str, scene: bool) -> Result<Option<u32>> {
        if !self.bindings.contains_key(mat) {
            let key = color_key(store, mat, 0)?;
            self.bindings.insert(mat.to_owned(), key);
        }
        let Some(key) = self.bindings.get(mat).and_then(Option::as_ref) else { return Ok(None) };
        if let Some(id) = self.loaded.get(key) {
            return Ok(*id);
        }
        self.loaded.insert(key.clone(), None);
        ensure!(self.textures.len() < 256);
        let tex = load(store, key, if scene { 512 } else { 2048 }, Mesh::MAX_TEX_BYTES - self.used)?;
        self.used += tex.rgba.len();
        let id = self.textures.len() as u32;
        self.textures.push(tex);
        self.loaded.insert(key.clone(), Some(id));
        Ok(Some(id))
    }
    pub fn assign(&mut self, store: &Store, target: &mut Mesh, slots: &[Slot], overrides: &[Option<String>], offset: u32, task: &Task) -> Result<()> {
        let mut sections = Vec::with_capacity(slots.len());
        for slot in slots {
            task.check()?;
            let mat = overrides.get(slot.index).and_then(Option::as_ref).or(slot.material.as_ref());
            let texture = mat.and_then(|m| match self.bind(store, m, target.scene) {
                Ok(id) => id,
                Err(e) => {
                    self.errors.push(format!("{m}: {e:#}"));
                    None
                }
            });
            let surface = if let Some(path) = mat.filter(|_| target.scene) {
                self.surfaces.get(store, path, 0).unwrap_or_else(|e| {
                    self.errors.push(format!("{path}: {e:#}"));
                    Default::default()
                })
            } else {
                Default::default()
            };
            sections.push(Section { end: offset + slot.end, texture, surface });
        }
        target.sections.extend(sections);
        Ok(())
    }
}
