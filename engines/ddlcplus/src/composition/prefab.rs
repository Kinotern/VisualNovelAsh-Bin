//! Baked prefab hierarchy used by RenpyLoadImage.Immediate; no filename-based pose combinations.
use crate::composition::{
    Asset,
    blocks::{array, int, text},
    render::{self, ID, Matrix, Part, Plan},
};
use anyhow::{Context, Result, ensure};
use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
};
use vnab_core::Task;
use vnab_unity::Value;
use vnab_unity_browser::gallery::UnityGallery;
fn number(v: &Value) -> Option<f64> {
    match v {
        Value::Float(n) => Some(*n as f64),
        Value::Double(n) => Some(*n),
        _ => v.as_i64().map(|n| n as f64),
    }
}
fn scalar(v: &Value, key: &str) -> Result<f64> {
    let n = v.get(key).and_then(number).with_context(|| format!("missing prefab scalar {key}"))?;
    ensure!(n.is_finite(), "nonfinite prefab scalar");
    Ok(n)
}
type Object = (usize, i64);
struct Graph<'a> {
    raw: &'a UnityGallery,
    values: HashMap<Object, Arc<Value>>,
    locations: HashMap<(std::path::PathBuf, usize), usize>,
    assets: HashMap<Object, Asset>,
}
impl Graph<'_> {
    fn value(&mut self, (source, id): Object) -> Result<Arc<Value>> {
        if let Some(v) = self.values.get(&(source, id)) {
            return Ok(v.clone());
        }
        let s = &self.raw.sources[source];
        let obj = s.parsed.ser.objects.iter().find(|o| o.path_id == id).context("prefab object reference missing")?;
        let ty = s.parsed.ser.type_of(obj).context("prefab type missing")?;
        let tree = ty
            .node
            .as_ref()
            .or_else(|| vnab_unity::fallback_tree(&s.parsed.ser.unity_version, ty.class_id))
            .with_context(|| format!("prefab type tree missing {} / class {} / {id}", s.parsed.path.display(), ty.class_id))?;
        let v = Arc::new(vnab_unity::read_object(tree, s.parsed.ser.object_bytes(&s.parsed.data, obj)?)?);
        self.values.insert((source, id), v.clone());
        Ok(v)
    }
    fn reference(&self, source: usize, p: &Value) -> Result<Object> {
        let id = int(p, "m_PathID");
        ensure!(id != 0, "null prefab reference");
        let source = if let Some((parsed, node)) = self.raw.sources[source].parsed.external(p)? {
            *self.locations.get(&(parsed.path.clone(), node)).context("referenced prefab source absent from index")?
        } else {
            source
        };
        Ok((source, id))
    }
    fn components(&mut self, go: Object) -> Result<Vec<Object>> {
        let value = self.value(go)?;
        array(&value, "m_Component").iter().map(|v| self.reference(go.0, v.get("component").unwrap_or(v))).collect()
    }
    fn class(&self, (source, id): Object) -> Option<i32> {
        let s = &self.raw.sources[source];
        s.parsed.ser.objects.iter().find(|o| o.path_id == id).and_then(|o| s.parsed.ser.type_of(o)).map(|t| t.class_id)
    }
    fn walk(&mut self, transform: Object, parent: Matrix, parts: &mut Vec<Part>, size: &mut [f64; 2], visited: &mut HashSet<Object>) -> Result<()> {
        ensure!(visited.len() < 256 && visited.insert(transform), "prefab hierarchy cycle/size limit");
        let t = self.value(transform)?;
        let go = self.reference(transform.0, t.get("m_GameObject").context("transform game object missing")?)?;
        let object = self.value(go)?;
        if int(&object, "m_IsActive") == 0 {
            return Ok(());
        }
        let q = t.get("m_LocalRotation").context("prefab rotation missing")?;
        ensure!(scalar(q, "x")?.abs() < 1e-5 && scalar(q, "y")?.abs() < 1e-5, "3D prefab projection unsupported");
        let (z, w) = (scalar(q, "z")?, scalar(q, "w")?);
        let norm = z * z + w * w;
        ensure!(norm > 1e-8, "invalid prefab quaternion");
        let (c, s) = (1. - 2. * z * z / norm, 2. * z * w / norm);
        let scale = t.get("m_LocalScale").context("prefab scale missing")?;
        let pos = t.get("m_LocalPosition").context("prefab position missing")?;
        let (sx, sy) = (scalar(scale, "x")?, scalar(scale, "y")?);
        let local = [c * sx, s * sx, -s * sy, c * sy, scalar(pos, "x")?, scalar(pos, "y")?];
        let matrix = render::mul(parent, local);
        for component in self.components(go)? {
            if self.class(component) != Some(212) {
                continue;
            }
            let renderer = self.value(component)?;
            if renderer.get("m_Enabled").and_then(Value::as_i64) == Some(0) {
                continue;
            }
            let ptr = renderer.get("m_Sprite").context("prefab SpriteRenderer has no sprite")?;
            let sprite = self.reference(component.0, ptr)?;
            let value = self.value(sprite)?;
            let rect = value.get("m_Rect").context("prefab Sprite rect missing")?;
            let (width, height) = (scalar(rect, "width")?, scalar(rect, "height")?);
            let units = scalar(&value, "m_PixelsToUnits")?;
            ensure!(units > 0., "invalid sprite units");
            let pivot = value.get("m_Pivot").context("prefab sprite pivot missing")?;
            let (px, py) = (scalar(pivot, "x")?, scalar(pivot, "y")?);
            let fx = if int(&renderer, "m_FlipX") != 0 { -1. } else { 1. };
            let fy = if int(&renderer, "m_FlipY") != 0 { -1. } else { 1. };
            let image = [fx / units, 0., 0., -fy / units, -px * width * fx / units, (1. - py) * height * fy / units];
            let color = renderer.get("m_Color").context("prefab Sprite color missing")?;
            let color = [scalar(color, "r")?, scalar(color, "g")?, scalar(color, "b")?, scalar(color, "a")?];
            let asset = self.assets.get(&sprite).context("prefab sprite not available in raw image index")?.clone();
            ensure!(asset.size == [width.round() as u32, height.round() as u32], "Sprite canvas metadata mismatch");
            parts.push(Part { asset, name: text(&object, "m_Name").to_owned(), matrix: render::mul(matrix, image), color, parent_offset: None });
            size[0] = size[0].max(width * sx.abs());
            size[1] = size[1].max(height * sy.abs());
        }
        for child in array(&t, "m_Children") {
            let child = self.reference(transform.0, child)?;
            self.walk(child, matrix, parts, size, visited)?;
        }
        Ok(())
    }
}
pub(crate) fn collect(raw: &UnityGallery, keys: &HashSet<String>, task: &Task) -> Result<HashMap<String, Result<Plan, String>>> {
    let locations = raw.sources.iter().enumerate().map(|(i, s)| ((s.parsed.path.clone(), s.node), i)).collect();
    let mut graph = Graph { raw, values: HashMap::new(), locations, assets: HashMap::new() };
    for (key, r) in &raw.records {
        let source = &raw.sources[r.source];
        let object = &source.parsed.ser.objects[r.index];
        if r.class_id != 213 {
            continue;
        }
        let value = raw.value(r)?;
        let rect = value.get("m_Rect").context("Sprite rect missing")?;
        let size = [scalar(rect, "width")?.round() as u32, scalar(rect, "height")?.round() as u32];
        graph.assets.insert((r.source, object.path_id), Asset { key: key.clone(), size, alternatives: vec![] });
    }
    let mut candidates = Vec::new();
    for (si, source) in raw.sources.iter().enumerate() {
        task.check()?;
        for o in &source.parsed.ser.objects {
            if source.parsed.ser.type_of(o).is_none_or(|t| t.class_id != 1) {
                continue;
            }
            let object = (si, o.path_id);
            let v = graph.value(object)?;
            let name = text(&v, "m_Name");
            if !keys.contains(name) {
                continue;
            }
            let Some(transform) = graph.components(object)?.into_iter().find(|&c| graph.class(c) == Some(4)) else { continue };
            let t = graph.value(transform)?;
            if t.get("m_Father").is_some_and(|p| int(p, "m_PathID") == 0) {
                candidates.push((name.to_owned(), transform));
            }
        }
    }
    let mut result = HashMap::new();
    for (name, transform) in candidates {
        task.check()?;
        let plan = (|| -> Result<Plan> {
            let mut parts = Vec::new();
            let mut size = [0f64; 2];
            graph.walk(transform, ID, &mut parts, &mut size, &mut HashSet::new())?;
            ensure!(!parts.is_empty(), "prefab has no drawable SpriteRenderer");
            let size = size.map(|n| n.round() as u32);
            ensure!(size.iter().all(|&n| n > 0 && n <= 8192), "invalid prefab logical size");
            let project = [1., 0., 0., -1., size[0] as f64 / 2., size[1] as f64 / 2.];
            for part in &mut parts {
                part.matrix = render::mul(project, part.matrix)
            }
            Ok(Plan { size, parts })
        })()
        .map_err(|e| format!("{e:#}"));
        ensure!(result.insert(name.clone(), plan).is_none(), "ambiguous prefab name {name}");
    }
    Ok(result)
}
