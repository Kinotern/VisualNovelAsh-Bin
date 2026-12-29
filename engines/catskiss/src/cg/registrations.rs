//! Typed ResourceManager/AssetBundle registration edges, including Sprite -> texture.
use super::{binary::Ptr, path_key, target};
use anyhow::{Context, Result};
use std::collections::{BTreeMap, BTreeSet};
use vnab_core::Task;
use vnab_unity as unity;
use vnab_unity_browser::gallery::UnityGallery;
pub(super) fn read(raw: &UnityGallery, task: &Task) -> Result<BTreeMap<String, BTreeSet<String>>> {
    let mut images = BTreeMap::new();
    for (key, record) in &raw.records {
        let source = &raw.sources[record.source];
        images.insert((path_key(&source.parsed.path), source.node, source.parsed.ser.objects[record.index].path_id), key.clone());
    }
    let mut result: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for source in &raw.sources {
        task.check()?;
        for entry in vnab_unity_browser::containers::entries(&source.parsed)? {
            let id = target(&source.parsed, source.node, Ptr { file: i32::try_from(entry.file_id)?, id: entry.path_id })?;
            if let Some(key) = images.get(&id) {
                result.entry(key.clone()).or_default().insert(format!(
                    "{} / {}",
                    source.parsed.path.file_name().unwrap_or_default().to_string_lossy(),
                    entry.path
                ));
            }
        }
    }
    for (key, record) in &raw.records {
        task.check()?;
        if record.class_id != 213 {
            continue;
        }
        let value = raw.value(record)?;
        let ptr = value.get("m_RD").and_then(|v| v.get("texture")).context("Sprite texture missing")?;
        let file = i32::try_from(ptr.get("m_FileID").and_then(unity::Value::as_i64).context("texture file ID missing")?)?;
        let id = ptr.get("m_PathID").and_then(unity::Value::as_i64).context("texture ID missing")?;
        let source = &raw.sources[record.source];
        if let Some(texture) = images.get(&target(&source.parsed, source.node, Ptr { file, id })?) {
            let paths = result.get(key).cloned().unwrap_or_default();
            for path in paths {
                result
                    .entry(texture.clone())
                    .or_default()
                    .insert(format!("{path} -> Sprite#{} -> Texture2D#{id}", source.parsed.ser.objects[record.index].path_id));
            }
        }
    }
    Ok(result)
}
