//! Unversioned UE5.8 properties used by this project's placed components.
//! A zero mask removes payload bytes, not property indices.
use crate::{
    game::Store,
    read::Reader,
    zen::{Export, Package},
};
use anyhow::{Context, Result, bail, ensure};
use std::collections::HashMap;

pub fn fields(r: &mut Reader<'_>) -> Result<[bool; 256]> {
    let mut mask = Vec::new();
    let mut present = [false; 256];
    let mut index = 0;
    for _ in 0..128 {
        let f = r.int(2)?;
        index += f & 127;
        let end = index + (f >> 9);
        ensure!(end <= 256, "component schema");
        present[index..end].fill(true);
        if f & 128 != 0 {
            mask.extend(index..end);
        }
        index = end;
        if f & 256 != 0 {
            let len = match mask.len() {
                0 => 0,
                1..=8 => 1,
                9..=16 => 2,
                n => n.div_ceil(32) * 4,
            };
            let bits = r.take(len)?;
            for (bit, id) in mask.into_iter().enumerate() {
                if bits[bit / 8] & (1 << (bit % 8)) != 0 {
                    present[id] = false;
                }
            }
            return Ok(present);
        }
    }
    bail!("component fragment count")
}

type Vec3 = [f64; 3];
fn vector(r: &mut Reader<'_>) -> Result<Vec3> {
    let mut v = [0.; 3];
    for a in &mut v {
        *a = f64::from_bits(r.int(8)? as u64);
        ensure!(a.is_finite() && a.abs() < 1e8, "invalid transform");
    }
    Ok(v)
}

#[derive(Clone, Default)]
pub struct Component {
    pub asset: Option<String>,
    pub overrides: Vec<Option<String>>,
    parent: usize,
    pos: Option<Vec3>,
    rot: Option<Vec3>,
    scale: Option<Vec3>,
}
impl Component {
    pub fn attached_pose(parent: usize, r: &mut Reader<'_>) -> Result<Self> {
        let mut c = Self { parent, ..Default::default() };
        c.read_pose(r, &[true; 3])?;
        Ok(c)
    }
    fn read_pose(&mut self, r: &mut Reader<'_>, f: &[bool]) -> Result<()> {
        for (slot, &present) in [&mut self.pos, &mut self.rot, &mut self.scale].into_iter().zip(f) {
            if present {
                *slot = Some(vector(r)?);
            }
        }
        Ok(())
    }
    fn scene(e: &Export, d: &[u8]) -> Result<Self> {
        let mut r = Reader(d);
        let f = fields(&mut r)?;
        let offset = match e.class.as_str() {
            "SceneComponent" => 0,
            "BCS_FaceCameraComponent" => 1,
            _ => bail!("unsupported parent {}", e.class),
        };
        let mut c = Self::default();
        if f[1 + offset] {
            c.parent = r.next()?;
        }
        c.read_pose(&mut r, &f[5 + offset..])?;
        Ok(c)
    }

    fn apply(&mut self, p: &Package, d: &[u8], template: bool) -> Result<()> {
        let mut r = Reader(d);
        let f = fields(&mut r)?;
        if f[4] {
            self.asset = Some(p.reference(r.next()? as i32)?.into());
        }
        r.take(usize::from(f[7]) + usize::from(f[22]))?;
        if f[46] {
            let n = r.count(256)?;
            for i in 0..n {
                let id = r.next()? as i32;
                if id < 0 {
                    if self.overrides.len() <= i {
                        self.overrides.resize(i + 1, None);
                    }
                    self.overrides[i] = Some(p.reference(id)?.into());
                }
            }
        }
        // The cooked body instance at field 146 has its own variable-length
        // schema. Locate the pose from the fixed native tail for these layouts.
        let parent = f[167] && !template;
        if !parent && !f[171..174].contains(&true) {
            return Ok(());
        }
        if f[199] {
            // Delegate arrays after the pose: use the known compact body
            // layout only; never interpret arbitrary delegate bytes as XYZ.
            if f[146] {
                ensure!(r.take(6)? == [43, 3, 255, 255, 96, 69], "body instance");
            }
        } else {
            let after = [179, 185, 192, 207].into_iter().filter(|&id| f[id]).count();
            let bytes = 20 + after + 24 * f[171..174].iter().filter(|&&v| v).count() + 4 * usize::from(parent);
            r.take(r.0.len().checked_sub(bytes).context("component pose offset")?)?;
        }
        if parent {
            self.parent = r.next()?;
        }
        self.read_pose(&mut r, &f[171..])?;
        Ok(())
    }
    pub fn placed(p: &Package, e: &Export, x: &[u8], store: &Store, cache: &mut HashMap<(String, usize), Self>) -> Result<Self> {
        let d = e.data(x)?;
        let f = fields(&mut Reader(d))?;
        let mut c = Self::default();
        if !f[4]
            && let Some((path, id)) = p.template(e)
        {
            let key = (path.to_owned(), id);
            if let Some(t) = cache.get(&key) {
                c = t.clone()
            } else {
                let raw = store.get(path, 16 << 20)?;
                let bp = Package::parse(&raw, &store.classes)?;
                let t = bp.exports.iter().find(|t| t.class == "StaticMeshComponent" && t.public_id == id).context("component template")?;
                c.apply(&bp, t.data(&raw)?, true)?;
                cache.insert(key, c.clone());
            }
        }
        c.apply(p, d, false)?;
        Ok(c)
    }
}

#[derive(Clone, Copy)]
pub struct Transform {
    m: [Vec3; 3],
    t: Vec3,
}
impl Transform {
    fn new(c: &Component) -> Self {
        let [p, y, r] = c.rot.unwrap_or_default().map(f64::to_radians);
        let (sp, cp) = p.sin_cos();
        let (sy, cy) = y.sin_cos();
        let (sr, cr) = r.sin_cos();
        let [x, y, z] = c.scale.unwrap_or([1.; 3]);
        Self {
            m: [
                [cp * cy * x, (sr * sp * cy - cr * sy) * y, -(cr * sp * cy + sr * sy) * z],
                [cp * sy * x, (sr * sp * sy + cr * cy) * y, (sr * cy - cr * sp * sy) * z],
                [sp * x, -sr * cp * y, cr * cp * z],
            ],
            t: c.pos.unwrap_or_default(),
        }
    }
    fn point(self, v: Vec3) -> Vec3 {
        std::array::from_fn(|i| self.t[i] + (0..3).map(|j| self.m[i][j] * v[j]).sum::<f64>())
    }
    fn compose(self, local: Self) -> Self {
        Self { t: self.point(local.t), m: std::array::from_fn(|i| std::array::from_fn(|j| (0..3).map(|k| self.m[i][k] * local.m[k][j]).sum())) }
    }
    pub fn vertex(self, [x, y, z, u, v]: [f32; 5]) -> [f32; 5] {
        let [a, b, c] = self.point([x.into(), y.into(), z.into()]);
        [a as f32, b as f32, c as f32, u, v]
    }
    pub fn world(p: &Package, x: &[u8], c: &Component, local: &HashMap<usize, Component>) -> Result<Self> {
        let mut result = Self::new(c);
        let mut next = c.parent;
        let mut seen = Vec::new();
        while next != 0 {
            ensure!(seen.len() < 32 && !seen.contains(&next), "attachment cycle");
            seen.push(next);
            let parent = if let Some(a) = local.get(&next) {
                a.clone()
            } else {
                let e = p.exports.get(next - 1).context("parent component")?;
                Component::scene(e, e.data(x)?)?
            };
            result = Self::new(&parent).compose(result);
            next = parent.parent;
        }
        Ok(result)
    }
}

/// Place the stored CameraComponent. The six known WarpPoint cameras
/// share a template. Runtime controller rotation is deliberately not applied.
pub fn viewpoint(p: &Package, x: &[u8], e: &Export, store: &Store, local: &HashMap<usize, Component>) -> Result<vnab_core::browse::mesh::Viewpoint> {
    let (key, id) = p.template(e).context("camera template")?;
    let bytes = store.get(key, 4 << 20)?;
    let bp = Package::parse(&bytes, &store.classes)?;
    let template = bp.exports.iter().find(|e| e.class == "CameraComponent" && id == e.public_id).context("camera template export")?;
    let mut source = Reader(template.data(&bytes)?);
    let props = fields(&mut source)?;
    ensure!(props.iter().enumerate().filter_map(|(i, &v)| v.then_some(i)).eq([0, 12, 31]), "unknown camera template layout");
    let fov = f32::from_bits(source.next()? as u32);
    source.take(1)?;
    let mut c = Component { pos: Some(vector(&mut source)?), ..Default::default() };
    let mut raw = Reader(e.data(x)?);
    let f = fields(&mut raw)?;
    ensure!(f[27] && f.iter().enumerate().all(|(i, &v)| !v || matches!(i, 27 | 31 | 32 | 59 | 67)), "unknown placed camera layout");
    c.parent = raw.next()?;
    c.read_pose(&mut raw, &f[31..])?;
    let world = Transform::world(p, x, &c, local)?;
    let mut name = p.export_name(e);
    if let Some(actor) = p.exports.get(e.outer) {
        name = p.export_name(actor);
        let d = actor.data(x)?;
        if d.starts_with(&[0, 6, 57, 2, 3, 2, 17, 3])
            && crate::read::u(d, 32).ok() == Some(0)
            && let Some(tag) = p.names.get(crate::read::u(d, 28)?)
        {
            name = format!("{tag} · {name}");
        }
    }
    Ok(camera(world, name, fov))
}

pub fn cinematic(pose: [f64; 9], fov: f32) -> vnab_core::browse::mesh::Viewpoint {
    let world = Transform::new(&Component { pos: Some([pose[0], pose[1], pose[2]]), rot: Some([pose[4], pose[5], pose[3]]), ..Default::default() });
    camera(world, "CineCameraActor".into(), fov)
}

fn camera(world: Transform, name: String, fov: f32) -> vnab_core::browse::mesh::Viewpoint {
    let axis = |j: usize, sign: f64| {
        let v: Vec3 = std::array::from_fn(|i| world.m[i][j] * sign);
        let len = v.iter().map(|x| x * x).sum::<f64>().sqrt();
        v.map(|x| (x / len) as f32)
    };
    vnab_core::browse::mesh::Viewpoint { name, position: world.t.map(|x| x as f32), axes: [axis(1, 1.), axis(2, -1.), axis(0, 1.)], fov }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn local_to_world() {
        let a = Transform::new(&Component { rot: Some([0., 90., 0.]), pos: Some([10., 0., 0.]), ..Default::default() });
        let b = Transform::new(&Component { pos: Some([1., 2., 3.]), scale: Some([2., 1., 1.]), ..Default::default() });
        assert_eq!(a.compose(b).vertex([2., 0., 0., 0., 1.]), [8., 5., 3., 0., 1.]);
    }
    #[test]
    fn zero_mask() -> Result<()> {
        let mut r = Reader(&[0x84, 7, 2, 99]);
        let f = fields(&mut r)?;
        assert_eq!(f[4..7], [true, false, true]);
        assert_eq!(r.0, [99]);
        assert!(fields(&mut Reader(&[0x84, 7])).is_err());
        Ok(())
    }
}
