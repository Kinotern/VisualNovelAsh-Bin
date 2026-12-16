use anyhow::{Context, Result};
use std::collections::HashMap;
use vnab_unity as unity;
pub(super) fn declared(raw: &vnab_unity_browser::gallery::UnityGallery) -> Result<HashMap<String, crate::composition::Asset>> {
    let by_object: HashMap<_, _> = raw.records.iter().map(|(key, r)| ((r.source, r.index), key.clone())).collect();
    let mut result: HashMap<String, crate::composition::Asset> = HashMap::new();
    for (source_index, source) in raw.sources.iter().enumerate() {
        for object in &source.parsed.ser.objects {
            let Some(ty) = source.parsed.ser.type_of(object).filter(|t| t.class_id == 142) else { continue };
            let Some(tree) = &ty.node else { continue };
            let value = unity::read_object(tree, source.parsed.ser.object_bytes(&source.parsed.data, object)?)?;
            for entry in crate::composition::blocks::array(&value, "m_Container") {
                let Some(path) = entry.get("first").and_then(unity::Value::as_str) else { continue };
                if !path.contains("/images/") && !path.contains("/gui/") {
                    continue;
                }
                let Some(ptr) = entry.get("second").and_then(|v| v.get("asset")) else { continue };
                if ptr.get("m_FileID").and_then(unity::Value::as_i64) != Some(0) {
                    continue;
                }
                let id = ptr.get("m_PathID").and_then(unity::Value::as_i64);
                let Some(index) = source.parsed.ser.objects.iter().position(|o| Some(o.path_id) == id) else { continue };
                let Some(key) = by_object.get(&(source_index, index)) else { continue };
                let r = &raw.records[key];
                let value = raw.value(r)?;
                let size = if r.class_id == unity::class_id::TEXTURE2D {
                    [
                        value.get("m_Width").and_then(unity::Value::as_u64).unwrap_or(0) as u32,
                        value.get("m_Height").and_then(unity::Value::as_u64).unwrap_or(0) as u32,
                    ]
                } else {
                    let rect = value.get("m_Rect").context("Sprite rect missing")?;
                    [
                        rect.get("width").and_then(unity::Value::as_u64).unwrap_or(0) as u32,
                        rect.get("height").and_then(unity::Value::as_u64).unwrap_or(0) as u32,
                    ]
                };
                let path = crate::composition::normalize(path);
                if let Some(old) = result.get_mut(&path) {
                    if old.key != *key && !old.alternatives.contains(key) {
                        old.alternatives.push(key.clone());
                    }
                    continue;
                }
                result.insert(path, crate::composition::Asset { key: key.clone(), size, alternatives: Vec::new() });
            }
        }
    }
    Ok(result)
}
