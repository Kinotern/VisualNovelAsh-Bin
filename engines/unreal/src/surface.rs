//! Read the material blend mode before interpreting any albedo alpha.
//! Known depth-only and unbound media surfaces remain available in wire/solid.
use crate::{
    game::Store,
    placement::fields,
    read::{Reader, u},
    zen::Package,
};
use anyhow::{Result, ensure};
use std::collections::HashMap;
use vnab_core::browse::mesh::Surface;

#[derive(Default)]
pub struct Surfaces(HashMap<String, Surface>);

impl Surfaces {
    pub fn get(&mut self, store: &Store, path: &str, depth: u8) -> Result<Surface> {
        if let Some(s) = self.0.get(path) {
            return Ok(*s);
        }
        if !store.files.contains_key(path) {
            return Ok(Surface::Opaque);
        }
        ensure!(depth < 8, "material parent cycle");
        let raw = store.get(path, 1 << 20)?;
        let p = Package::parse(&raw, &store.classes)?;
        let s = if let Ok(e) = p.export("Material") {
            let mut r = Reader(e.data(&raw)?);
            let f = fields(&mut r)?;
            if f[12] && !f[..12].contains(&true) {
                match r.int(1)? {
                    1 if path == "Bacchus/Art/Prop/GodRay/M_OpacityMask0.uasset" => Surface::Proxy,
                    1 => Surface::Masked,
                    mode @ (2 | 3) => Surface::Blend { tint: [255; 3], opacity: 96, additive: mode == 3 },
                    _ => Surface::Opaque,
                }
            } else {
                Surface::Opaque
            }
        } else if let Ok(e) = p.export("MaterialInstanceConstant") {
            let d = e.data(&raw)?;
            let mut r = Reader(d);
            let f = fields(&mut r)?;
            if !f[10] || f[0] || f[2..10].contains(&true) {
                return Ok(Surface::Opaque);
            }
            if f[1] {
                r.take(4)?;
            }
            let parent = p.reference(r.next()? as i32)?;
            let base = self.get(store, parent, depth + 1)?;
            if base == Surface::Masked
                && parent == "Bacchus/Art/Shared/BaseMaterial/BaseM_ChromaKey.uasset"
                && p.imports.iter().any(|s| s.contains("/MT_MainGame_Fam_"))
            {
                Surface::Proxy
            } else if let Surface::Blend { mut tint, mut opacity, additive } = base {
                // FMaterialParameterInfo (global) followed by scalar or linear RGB.
                for (i, entry) in d.windows(21).enumerate() {
                    if entry[..4] != [0, 7, 0, 7] || entry[8..17] != [0, 0, 0, 0, 2, 255, 255, 255, 255] {
                        continue;
                    }
                    let Some(name) = p.names.get(u(entry, 4)?) else { continue };
                    let channel = |j: usize| -> Result<f32> {
                        let x = f32::from_bits(u(d, i + 17 + j * 4)? as u32);
                        ensure!(x.is_finite(), "material parameter");
                        Ok(x.clamp(0., 1.))
                    };
                    match name.as_str() {
                        "Opacity" | "OpacityRate" | "Non-Highlight Opacity" => opacity = (channel(0)? * 255.).round() as u8,
                        "Param" if parent == "Bacchus/Art/Prop/GodRay/M_GodRay.uasset" => {
                            tint = [channel(0)?, channel(1)?, channel(2)?].map(|x| (x.sqrt() * 255.) as u8)
                        }
                        _ => {}
                    }
                }
                Surface::Blend { tint, opacity, additive }
            } else {
                base
            }
        } else {
            Surface::Opaque
        };
        self.0.insert(path.to_owned(), s);
        Ok(s)
    }
}
