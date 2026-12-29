//! PUKEY cooked UE5.8 component layouts. No Blueprint or shader execution.
use crate::{
    placement::fields,
    read::Reader,
    zen::{Export, Package},
};
use anyhow::{Context, Result, bail, ensure};
use vnab_core::browse::mesh::{Environment, Fog, Light, Source};

fn scalar(r: &mut Reader<'_>) -> Result<f32> {
    let v = f32::from_bits(r.next()? as u32);
    ensure!(v.is_finite() && v.abs() < 1e9, "invalid scalar");
    Ok(v)
}
fn vec3(r: &mut Reader<'_>) -> Result<[f32; 3]> {
    let mut v = [0.; 3];
    for x in &mut v {
        *x = f64::from_bits(r.int(8)? as u64) as f32;
        ensure!(x.abs() < 1e8, "invalid light transform");
    }
    Ok(v)
}

// All four fog sublevels bind the postprocess MID directly. Read named
// scalar/vector overrides, including zero-compressed parameter values.
fn fog(p: &Package, d: &[u8]) -> Result<Option<Fog>> {
    let mut r = Reader(d);
    let f = fields(&mut r)?;
    if !f[9] || f[..9].contains(&true) || p.reference(r.next()? as i32).ok() != Some("_Fab/StylizedRenderingSystem/Materials/Private/Fog/M_Fog.uasset") {
        return Ok(None);
    }
    ensure!(f[22] && f[23] && !f[10..22].contains(&true), "fog parameter schema");
    let (mut height, mut half, mut scale, mut color) = (None, None, None, None);
    for size in [1, 4] {
        for _ in 0..r.count(64)? {
            let entry = fields(&mut r)?;
            ensure!(entry[0] && !entry[2..].contains(&true) && r.take(2)? == [0, 7], "fog parameter info");
            let name = p.names.get(r.next()?).context("fog parameter name")?;
            ensure!(r.next()? == 0 && r.int(1)? == 2 && r.next()? == u32::MAX as usize, "non-global fog parameter");
            let mut value = [0.; 4];
            if entry[1] {
                for x in &mut value[..size] {
                    *x = scalar(&mut r)?;
                }
            }
            match (size, name.as_str()) {
                (1, "Fog Height") => height = Some(value[0]),
                (1, "Fog Half Density Height") => half = Some(value[0]),
                (1, "Camera Distance Scale") => scale = Some(value[0]),
                (4, "Fog Color") => color = Some([value[0], value[1], value[2]]),
                (1, "Only on Custom Depth" | "Stencil Mask Min") => ensure!(value[0] == 0., "stencil-specific fog"),
                (1, "Stencil Mask Max") => ensure!(value[0] == 255., "stencil-specific fog"),
                _ => {}
            }
        }
    }
    let fog = Fog {
        height: height.context("height")?,
        half_height: half.context("half density")?,
        distance: scale.context("distance")?,
        color: color.context("color")?,
    };
    ensure!(
        fog.height.abs() < 1e8
            && (0.001..=1e8).contains(&fog.half_height)
            && (0.001..=1e8).contains(&fog.distance)
            && fog.color.iter().all(|x| (0.0..=10000.).contains(x)),
        "fog range"
    );
    Ok(Some(fog))
}

// Read native light fields. Attached components require the full parent chain below.
fn light(kind: &str, d: &[u8]) -> Result<Light> {
    let mut r = Reader(d);
    let f = fields(&mut r)?;
    let intensity = match kind {
        "DirectionalLight" => 85,
        "SpotLight" => 56,
        "PointLight" => 54,
        "RectLight" => 58,
        _ => bail!("light class"),
    };
    let pos = intensity + 23;
    ensure!(f[pos], "light missing world position");
    let mut angles = [0f32, 44.];
    let mut power = 8.;
    let mut radius = None;
    let mut color = [1.; 3];
    let mut position = [0.; 3];
    let mut rot = [0.; 3];
    for (i, _) in f.iter().enumerate().filter(|(_, v)| **v) {
        if i == intensity {
            power = scalar(&mut r)?;
        } else if i == intensity + 1 {
            let b = r.take(4)?;
            color = [b[2], b[1], b[0]].map(|x| (x as f32 / 255.).powf(2.2));
        } else if kind != "DirectionalLight" && i == intensity - 46 {
            let distance = scalar(&mut r)?;
            ensure!((0.001..=1e8).contains(&distance), "attenuation radius");
            radius = Some(distance);
        } else if kind == "PointLight" && i == pos + 2 {
            vec3(&mut r)?;
        } else if i == pos {
            position = vec3(&mut r)?;
        } else if i == pos + 1 {
            rot = vec3(&mut r)?;
        } else if i == pos + 21 || i == intensity + 3 {
            r.take(1)?;
        } else if i == intensity - 3 || i == intensity - 2 {
            r.take(16)?;
        } else {
            match (kind, i) {
                ("SpotLight", 0 | 1) => angles[i] = scalar(&mut r)?,
                ("SpotLight", 2 | 7) | ("PointLight", 5) | ("RectLight", 9) => {
                    r.take(1)?;
                }
                ("DirectionalLight", 17) | ("SpotLight", 5 | 6 | 13 | 21 | 72) | ("PointLight", 2) | ("RectLight", 0..=3) => {
                    r.take(4)?;
                }
                _ => bail!("unsupported {kind} field {i}"),
            }
        }
    }
    ensure!(r.0.len() == 8 && power >= 0., "light tail or intensity");
    let (sp, cp) = rot[0].to_radians().sin_cos();
    let (sy, cy) = rot[1].to_radians().sin_cos();
    let source = match kind {
        "DirectionalLight" => Source::Sun,
        "RectLight" => Source::Rect,
        "SpotLight" => {
            let inner = angles[0].clamp(0., 88.9);
            let outer = angles[1].clamp(inner + 0.01, 89.);
            Source::Spot { inner_cos: inner.to_radians().cos(), outer_cos: outer.to_radians().cos() }
        }
        _ => Source::Point,
    };
    Ok(Light { source, power, radius, position, direction: [cp * cy, cp * sy, sp], color })
}

pub fn collect(
    env: &mut Environment, p: &Package, e: &Export, x: &[u8], store: &crate::game::Store, local: &std::collections::HashMap<usize, crate::placement::Component>,
) -> Result<Option<crate::placement::Transform>> {
    if e.class == "MaterialInstanceDynamic" && p.export_name(e) == "Main" && p.imports.iter().any(|k| k.ends_with("/Fog/M_Fog.uasset")) {
        if let Some(value) = fog(p, e.data(x)?)? {
            ensure!(env.fog.is_none(), "multiple fog volumes");
            env.fog = Some(value);
        }
    } else if let Some(kind @ ("DirectionalLight" | "PointLight" | "SpotLight" | "RectLight")) = e.class.strip_suffix("Component")
        && p.exports.get(e.outer).is_some_and(|owner| owner.class == kind)
    {
        ensure!(env.lights.len() < 64, "light count");
        env.lights.push(light(kind, e.data(x)?)?);
    } else if e.class == "PointLightComponent"
        && let Some((path, id)) = p.template(e)
        && path == "Bacchus/Gameplay/Prop/Candle/BP_LPCandle.uasset"
    {
        ensure!(env.lights.len() < 64, "light count");
        let bytes = store.get(path, 4 << 20)?;
        let bp = Package::parse(&bytes, &store.classes)?;
        let template =
            |e: &Export, id: usize| -> Result<&Export> { bp.exports.iter().find(|t| t.class == e.class && t.public_id == id).context("candle template") };
        let mut lamp = light("PointLight", template(e, id)?.data(&bytes)?)?;
        let mut record = Reader(e.data(x)?);
        ensure!(indices(&mut record, &[73, 105, 113])?, "placed candle light");
        let flip = p.exports.get(record.next()?.checked_sub(1).context("missing flipbook")?).context("candle parent")?;
        let (owner, fid) = p.template(flip).context("candle flipbook template")?;
        ensure!(owner == path && flip.class == "PaperFlipbookComponent" && flip.outer == e.outer);
        let mut placed = Reader(flip.data(x)?);
        ensure!(indices(&mut placed, &[132, 133, 164, 172])?, "placed candle flipbook");
        let parent = placed.next()?;
        ensure!(parent > 0 && local.contains_key(&parent) && p.exports[parent - 1].outer == e.outer);
        let mut pose = Reader(template(flip, fid)?.data(&bytes)?);
        ensure!(indices(&mut pose, &[0, 136, 137, 138])?, "candle flipbook pose");
        pose.take(4)?;
        let root = crate::placement::Component::attached_pose(parent, &mut pose)?;
        let world = crate::placement::Transform::world(p, x, &root, local)?;
        let [a, b, c] = lamp.position;
        let [x, y, z, ..] = world.vertex([a, b, c, 0., 0.]);
        ensure!([x, y, z].iter().all(|v| v.abs() < 1e8), "candle position");
        lamp.position = [x, y, z];
        env.lights.push(lamp);
        return Ok(Some(world));
    }
    Ok(None)
}

fn indices(r: &mut Reader<'_>, expected: &[usize]) -> Result<bool> {
    Ok(fields(r)?.iter().enumerate().filter_map(|(i, &on)| on.then_some(i)).eq(expected.iter().copied()))
}
