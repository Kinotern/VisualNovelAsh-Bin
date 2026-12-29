//! Native scene objects. IDs are scoped to their SerializedFile, never joined by name.
use super::binary::{Ptr, Reader};
use anyhow::{Context, Result, ensure};
use std::collections::{BTreeMap, BTreeSet};
use vnab_core::Task;
use vnab_unity_browser::game::Parsed;
#[derive(Clone, Debug)]
pub(super) struct Node {
    pub name: String,
    pub active: bool,
    pub layer: u32,
    pub tag: i16,
}
#[derive(Clone, Debug)]
pub(super) struct Transform {
    pub go: i64,
    pub position: [f32; 3],
    pub rotation: [f32; 4],
    pub scale: [f32; 3],
    pub parent: i64,
    pub children: Vec<i64>,
}
#[derive(Clone, Debug)]
pub(super) struct Sprite {
    pub go: i64,
    pub enabled: bool,
    pub sprite: Ptr,
    pub materials: Vec<Ptr>,
    pub color: [f32; 4],
    pub flip: [bool; 2],
    pub layer: i32,
    pub order: i16,
}
#[derive(Clone, Debug)]
pub(super) struct Camera {
    pub go: i64,
    pub half_height: f32,
    pub mask: u32,
}
#[derive(Clone, Debug)]
pub(super) struct Effect {
    pub blend: i32,
    pub base: [f32; 4],
    pub extra: [f32; 4],
}
#[derive(Clone, Debug)]
pub(super) struct Definition {
    pub go: i64,
    pub face: i64,
    pub component: i64,
    pub controls: Vec<i64>,
}
#[derive(Clone, Debug)]
pub(super) struct Control {
    pub go: i64,
    pub enabled: bool,
    pub left: Vec<super::rules::Action>,
    pub right: Vec<super::rules::Action>,
}
#[derive(Clone, Debug)]
pub(super) struct ItemController {
    pub dataset: i64,
    pub widgets: Vec<i64>,
}
#[derive(Clone, Debug)]
pub(super) struct ItemWidget {
    pub controller: i64,
    pub name: String,
    pub events: BTreeMap<i64, Vec<super::rules::Action>>,
}
#[derive(Default)]
pub(super) struct Graph {
    pub nodes: BTreeMap<i64, Node>,
    pub transforms: BTreeMap<i64, Transform>,
    pub by_go: BTreeMap<i64, i64>,
    pub sprites: BTreeMap<i64, Sprite>,
    pub definitions: Vec<Definition>,
    pub scripts: BTreeMap<i64, String>,
    pub cameras: Vec<Camera>,
    pub effects: BTreeMap<i64, Effect>,
    pub controls: BTreeMap<i64, Control>,
    pub datasets: BTreeMap<i64, super::rules::Rules>,
    pub item_controllers: BTreeMap<i64, ItemController>,
    pub item_widgets: BTreeMap<i64, ItemWidget>,
}
pub(super) fn script_name(parsed: &std::sync::Arc<Parsed>, ptr: Ptr) -> Result<String> {
    let pointer =
        vnab_unity::Value::Obj(vec![("m_FileID".into(), vnab_unity::Value::Int(ptr.file.into())), ("m_PathID".into(), vnab_unity::Value::Int(ptr.id))]);
    let ext = parsed.external(&pointer)?;
    let target = ext.as_ref().map_or(parsed, |(p, _)| p);
    let o = target.ser.objects.iter().find(|o| o.path_id == ptr.id).context("MonoScript target missing")?;
    ensure!(target.ser.type_of(o).is_some_and(|t| t.class_id == 115), "script pointer has wrong class");
    let mut r = Reader::new(target.ser.object_bytes(&target.data, o)?);
    r.string()?;
    r.skip(4 + 16)?;
    let class = r.string()?;
    let namespace = r.string()?;
    r.string()?;
    Ok(if namespace.is_empty() { class } else { format!("{namespace}.{class}") })
}
impl Graph {
    pub fn read(parsed: &std::sync::Arc<Parsed>, task: &Task) -> Result<Self> {
        ensure!(parsed.ser.unity_version == "2018.4.19f1", "unverified Cat’sKiss scene version: {}", parsed.ser.unity_version);
        let mut out = Self::default();
        let mut roots = BTreeSet::new();
        let mut script_cache = BTreeMap::new();
        for o in &parsed.ser.objects {
            task.check()?;
            let class = parsed.ser.type_of(o).context("scene type missing")?.class_id;
            if !matches!(class, 1 | 4 | 224 | 212 | 114 | 20) {
                continue;
            }
            let raw = parsed.ser.object_bytes(&parsed.data, o)?;
            let mut r = Reader::new(raw);
            (|| -> Result<()> {
                match class {
                    1 => {
                        for p in r.ptrs()? {
                            p.local()?;
                        }
                        let layer = r.i32()? as u32;
                        let name = r.string()?;
                        let tag = r.i16()?;
                        let active = r.u8()? != 0;
                        r.finish()?;
                        out.nodes.insert(o.path_id, Node { name, active, layer, tag });
                    }
                    4 | 224 => {
                        let go = r.ptr()?.local()?;
                        let rotation = r.floats()?;
                        let position = r.floats()?;
                        let scale = r.floats()?;
                        let children = r.ptrs()?.into_iter().map(Ptr::local).collect::<Result<_>>()?;
                        let parent = r.ptr()?.local()?;
                        if class == 224 {
                            r.skip(40)?;
                        }
                        r.finish()?;
                        ensure!(out.by_go.insert(go, o.path_id).is_none(), "duplicate GameObject transform");
                        out.transforms.insert(o.path_id, Transform { go, position, rotation, scale, parent, children });
                    }
                    212 => {
                        let go = r.ptr()?.local()?;
                        let enabled = r.u8()? != 0;
                        r.skip(6)?;
                        r.align()?;
                        r.skip(12 + 32)?;
                        let materials = r.ptrs()?;
                        r.skip(4 + 36)?;
                        let layer = r.i32()?;
                        let order = r.i16()?;
                        r.align()?;
                        let sprite = r.ptr()?;
                        let color = r.floats()?;
                        let flip = [r.u8()? != 0, r.u8()? != 0];
                        r.align()?;
                        ensure!(r.i32()? == 0, "sliced/tiled SpriteRenderer not supported");
                        r.skip(8 + 20)?;
                        r.finish()?;
                        out.sprites.insert(o.path_id, Sprite { go, enabled, sprite, materials, color, flip, layer, order });
                    }
                    20 => {
                        let go = r.ptr()?.local()?;
                        let enabled = r.u8()? != 0;
                        r.align()?;
                        r.skip(76)?;
                        let ortho = r.u8()? != 0;
                        r.skip(3)?;
                        let half_height = r.f32()?;
                        r.f32()?;
                        let mask = r.i32()? as u32;
                        if enabled && ortho && half_height > 0. {
                            out.cameras.push(Camera { go, half_height, mask });
                        }
                    }
                    114 => {
                        let (go, enabled, ptr) = r.mono()?;
                        let k = (ptr.file, ptr.id);
                        let name = if let Some(n) = script_cache.get(&k) {
                            String::clone(n)
                        } else {
                            let n = script_name(parsed, ptr)?;
                            script_cache.insert(k, n.clone());
                            n
                        };
                        if name == "CgData" {
                            let controls = r.ptrs()?.into_iter().map(Ptr::local).collect::<Result<_>>()?;
                            r.ptrs()?;
                            let face = r.ptr()?.local()?;
                            r.finish()?;
                            out.definitions.push(Definition { go: go.local()?, face, component: o.path_id, controls });
                        }
                        if name == "CgControlpart" {
                            let mut actions = || -> Result<Vec<super::rules::Action>> {
                                let n = r.count(8)?;
                                ensure!(n <= 128, "too many control actions");
                                (0..n)
                                    .map(|_| {
                                        let kind = i64::from(r.i32()?);
                                        ensure!((0..=11).contains(&kind), "unknown CG control event");
                                        Ok(super::rules::Action { kind, arg: r.string()? })
                                    })
                                    .collect()
                            };
                            let left = actions()?;
                            let right = actions()?;
                            r.i32()?;
                            r.finish()?;
                            out.controls.insert(o.path_id, Control { go: go.local()?, enabled, left, right });
                        }
                        if name == "NightTouchItemUIController" {
                            let dataset = r.ptr()?.local()?;
                            let widgets = r.ptrs()?.into_iter().map(Ptr::local).collect::<Result<_>>()?;
                            for _ in 0..4 {
                                r.ptr()?;
                            }
                            r.finish()?;
                            out.item_controllers.insert(o.path_id, ItemController { dataset, widgets });
                        }
                        if name == "NightTouchItemUIDisplayController" {
                            let payload = r.odin_envelope()?;
                            let nodes = super::odin::parse(&payload)?;
                            let entries = nodes.iter().find(|e| e.name == "butonEvents").context("item button event dictionary missing")?.array()?;
                            let mut events = BTreeMap::new();
                            for entry in entries {
                                let id = entry.field("$k")?.int()?;
                                let actions = entry
                                    .field("$v")?
                                    .array()?
                                    .iter()
                                    .map(|a| -> Result<super::rules::Action> {
                                        let kind = a.field("Event")?.int()?;
                                        ensure!((0..=11).contains(&kind), "unknown item button action");
                                        Ok(super::rules::Action { kind, arg: a.field("arg")?.text()?.into() })
                                    })
                                    .collect::<Result<Vec<_>>>()?;
                                ensure!(events.insert(id, actions).is_none(), "duplicate item button ID");
                            }
                            r.u8()?;
                            r.align()?;
                            r.u8()?;
                            r.align()?;
                            let name = r.string()?;
                            r.string()?;
                            for _ in 0..4 {
                                r.ptr()?;
                            }
                            let controller = r.ptr()?.local()?;
                            r.ptr()?;
                            r.finish()?;
                            out.item_widgets.insert(o.path_id, ItemWidget { controller, name, events });
                        }
                        if name == "CgDataSet" {
                            let payload = r.odin_envelope()?;
                            let mut rules = super::rules::Rules::parse(&super::odin::parse(&payload)?)?;
                            ensure!(r.i32()? == 0, "CgDataSet listener has persistent calls; unverified layout");
                            for p in r.ptrs()? {
                                let id = p.local()?;
                                roots.insert(id);
                                rules.roots.push(id);
                            }
                            out.datasets.insert(o.path_id, rules);
                        }
                        if name == "BlendModeShader2D.SpriteBlendModeLayerFX" && enabled {
                            let shader = r.ptr()?;
                            let value = vnab_unity::Value::Obj(vec![
                                ("m_FileID".into(), vnab_unity::Value::Int(shader.file.into())),
                                ("m_PathID".into(), vnab_unity::Value::Int(shader.id)),
                            ]);
                            let ext = parsed.external(&value)?;
                            let src = ext.as_ref().map_or(parsed, |(p, _)| p);
                            let object = src.ser.objects.iter().find(|o| o.path_id == shader.id).context("effect Shader missing")?;
                            ensure!(src.ser.type_of(object).is_some_and(|t| t.class_id == 48), "effect reference is not Shader");
                            let raw = src.ser.object_bytes(&src.data, object)?;
                            let name = b"Custom/BlendModeShader2D/SpriteBlendModeSharedGrab";
                            let mut encoded = Vec::from((name.len() as i32).to_le_bytes());
                            encoded.extend_from_slice(name);
                            ensure!(raw.windows(encoded.len()).any(|s| s == encoded), "unverified CG grab Shader");
                            let blend = r.i32()?;
                            r.i32()?;
                            let base = r.floats()?;
                            ensure!(r.u8()? == 0, "gray-base CG shader unsupported");
                            r.align()?;
                            let extra = r.floats()?;
                            ensure!(r.u8()? == 0, "pixel-snapped CG material requires separate vertex sampling");
                            r.align()?;
                            r.finish()?;
                            out.effects.insert(go.local()?, Effect { blend, base, extra });
                        }
                        out.scripts.insert(o.path_id, name);
                    }
                    _ => unreachable!(),
                }
                Ok(())
            })()
            .with_context(|| format!("class {class} PathID {} bytes {}", o.path_id, raw.len()))?;
        }
        out.definitions.retain(|d| roots.contains(&d.component));
        // The native mouse path raycasts components in the scene; the serialized
        // editor list does not include every interactive child.
        let controls = out
            .definitions
            .iter()
            .map(|d| -> Result<Vec<i64>> {
                let subtree = out.descendants(d.go)?.into_iter().collect::<BTreeSet<_>>();
                let mut ids = d.controls.iter().copied().collect::<BTreeSet<_>>();
                ids.extend(out.controls.iter().filter(|(_, c)| subtree.contains(&c.go)).map(|(id, _)| *id));
                Ok(ids.into_iter().collect())
            })
            .collect::<Result<Vec<_>>>()?;
        for (d, controls) in out.definitions.iter_mut().zip(controls) {
            d.controls = controls;
        }

        Ok(out)
    }
    pub fn transform(&self, go: i64) -> Result<&Transform> {
        self.by_go.get(&go).and_then(|id| self.transforms.get(id)).context("scene transform missing")
    }
    pub fn children(&self, go: i64) -> Result<Vec<i64>> {
        self.transform(go)?.children.iter().map(|id| self.transforms.get(id).map(|t| t.go).context("child transform missing")).collect()
    }
    pub fn matrix(&self, go: i64) -> Result<([f32; 6], f32)> {
        let mut chain = Vec::new();
        let mut t = self.transform(go)?;
        let mut seen = BTreeSet::new();
        loop {
            ensure!(seen.insert(t.go) && chain.len() < 128, "cyclic/deep Unity transform");
            chain.push(t);
            if t.parent == 0 {
                break;
            }
            t = self.transforms.get(&t.parent).context("parent transform missing")?;
        }
        let mut m = [1., 0., 0., 1., 0., 0.];
        let mut z = 0.;
        for t in chain.into_iter().rev() {
            ensure!(t.rotation[0].abs() < 0.0001 && t.rotation[1].abs() < 0.0001, "3D-tilted SpriteRenderer requires mesh projection");
            let [_, _, q, w] = t.rotation;
            let a = 1. - 2. * q * q;
            let b = 2. * q * w;
            let local = [a * t.scale[0], b * t.scale[0], -b * t.scale[1], a * t.scale[1], t.position[0], t.position[1]];
            m = mul(m, local);
            z += t.position[2];
        }
        Ok((m, z))
    }
    pub fn active(&self, go: i64, root: i64, overrides: &BTreeMap<i64, bool>) -> Result<bool> {
        let mut t = self.transform(go)?;
        let mut seen = BTreeSet::new();
        loop {
            ensure!(seen.insert(t.go) && seen.len() < 128, "cyclic activation ancestry");
            let node = self.nodes.get(&t.go).context("GameObject missing")?;
            if t.go != root && !overrides.get(&t.go).copied().unwrap_or(node.active) {
                return Ok(false);
            }
            if t.go == root {
                return Ok(true);
            }
            ensure!(t.parent != 0, "object is outside CG root");
            t = self.transforms.get(&t.parent).context("parent transform missing")?;
        }
    }
    pub fn descendants(&self, root: i64) -> Result<Vec<i64>> {
        let mut pending = vec![root];
        let mut out = Vec::new();
        let mut seen = BTreeSet::new();
        while let Some(go) = pending.pop() {
            ensure!(seen.insert(go) && seen.len() < 10000, "cyclic/large CG hierarchy");
            out.push(go);
            pending.extend(self.children(go)?.into_iter().rev());
        }
        Ok(out)
    }
}
pub(super) fn mul(a: [f32; 6], b: [f32; 6]) -> [f32; 6] {
    [
        a[0] * b[0] + a[2] * b[1],
        a[1] * b[0] + a[3] * b[1],
        a[0] * b[2] + a[2] * b[3],
        a[1] * b[2] + a[3] * b[3],
        a[0] * b[4] + a[2] * b[5] + a[4],
        a[1] * b[4] + a[3] * b[5] + a[5],
    ]
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn parent_transform_composes_before_child() {
        let a = [2., 0., 0., 2., 10., 20.];
        let b = [1., 0., 0., 1., 3., 4.];
        assert_eq!(mul(a, b), [2., 0., 0., 2., 16., 28.]);
    }
}
