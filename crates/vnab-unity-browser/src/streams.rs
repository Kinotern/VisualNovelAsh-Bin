//! Reverse index for Unity resource streams. Listing reads metadata, never stream payloads.
use crate::game::{Parsed, UnityGame, external_range, quick_name};
use anyhow::{Context, Result, ensure};
use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
    sync::Arc,
};
use vnab_unity as unity;

pub fn is_stream(path: &Path) -> bool {
    path.extension().is_some_and(|v| v.eq_ignore_ascii_case("resS") || v.eq_ignore_ascii_case("resource"))
}
pub fn owner(path: &Path) -> Option<PathBuf> {
    if !is_stream(path) {
        return None;
    }
    let stem = path.file_stem()?.to_string_lossy();
    let parent = path.parent()?;
    let direct = parent.join(stem.as_ref());
    if direct.is_file() && super::game::is_serialized(&direct) {
        return Some(direct);
    }
    let assets = parent.join(format!("{stem}.assets"));
    (assets.is_file() && super::game::is_serialized(&assets)).then_some(assets)
}
fn leaf(path: &str) -> &str {
    path.rsplit(['/', '\\']).next().unwrap_or(path)
}
fn matches_stream(source: &str, owner: &Path, wanted: &str, offset: u64, size: u64, length: u64) -> Result<bool> {
    if size == 0 {
        return Ok(false);
    }
    let fallback = format!("{}.resS", owner.file_name().unwrap_or_default().to_string_lossy());
    let source = if source.is_empty() { fallback.as_str() } else { leaf(source) };
    if !source.eq_ignore_ascii_case(leaf(wanted)) {
        return Ok(false);
    }
    ensure!(offset.checked_add(size).is_some_and(|end| end <= length), "Unity stream range exceeds {wanted}: {offset}+{size}, file size {length}");
    Ok(true)
}
pub struct Entry {
    pub path: PathBuf,
    pub node: usize,
    pub index: usize,
    pub class_id: i32,
    pub name: String,
    pub size: u64,
}
fn collect(parsed: &Arc<Parsed>, node: usize, wanted: &str, length: u64) -> Result<Vec<Entry>> {
    let mut out = Vec::new();
    let mut textures = BTreeSet::new();
    for (index, object) in parsed.ser.objects.iter().enumerate() {
        let Some(ty) = parsed.ser.type_of(object) else { continue };
        if !matches!(ty.class_id, unity::class_id::TEXTURE2D | unity::class_id::AUDIO_CLIP | unity::class_id::VIDEO_CLIP) {
            continue;
        }
        let Some(tree) = ty.node.as_ref().or_else(|| unity::fallback_tree(&parsed.ser.unity_version, ty.class_id)) else { continue };
        let raw = parsed.ser.object_bytes(&parsed.data, object)?;
        let value = unity::read_object(tree, raw)?;
        let Some(range) = value.get("m_StreamData").or_else(|| value.get("m_Resource")) else { continue };
        let (source, offset, size) = external_range(range)?;
        if !matches_stream(&source, &parsed.path, wanted, offset, size, length)? {
            continue;
        }
        if ty.class_id == unity::class_id::TEXTURE2D {
            textures.insert(object.path_id);
        }
        out.push(Entry {
            path: parsed.path.clone(),
            node,
            index,
            class_id: ty.class_id,
            name: quick_name(raw).unwrap_or_else(|| format!("PathID {}", object.path_id)),
            size,
        });
    }
    // Preserve the cropped Sprite view as well as its backing Texture2D; no expressions are stacked.
    for (index, object) in parsed.ser.objects.iter().enumerate() {
        let Some(ty) = parsed.ser.type_of(object).filter(|t| t.class_id == unity::class_id::SPRITE) else { continue };
        let raw = parsed.ser.object_bytes(&parsed.data, object)?;
        let value = if let Some(tree) = ty.node.as_ref().or_else(|| unity::fallback_tree(&parsed.ser.unity_version, ty.class_id)) {
            unity::read_object(tree, raw)?
        } else if parsed.ser.unity_version == "2018.4.19f1" {
            crate::sprite2018::parse(raw)?
        } else {
            continue;
        };
        let Some(pointer) = value.get("m_RD").and_then(|v| v.get("texture")) else { continue };
        if pointer.get("m_FileID").and_then(unity::Value::as_i64).unwrap_or(0) != 0 {
            continue;
        }
        if !pointer.get("m_PathID").and_then(unity::Value::as_i64).is_some_and(|id| textures.contains(&id)) {
            continue;
        }
        out.push(Entry {
            path: parsed.path.clone(),
            node,
            index,
            class_id: ty.class_id,
            name: quick_name(raw).unwrap_or_else(|| format!("PathID {}", object.path_id)),
            size: u64::from(object.size),
        });
    }
    Ok(out)
}
pub fn entries(game: &UnityGame, path: &Path, stream_node: Option<usize>) -> Result<Vec<Entry>> {
    if let Some(stream_node) = stream_node {
        let bundle = crate::bundle::Bundle::open(path, game.adapter.crypto)?;
        let stream = bundle.nodes.get(stream_node).context("Unity stream node missing")?;
        ensure!(is_stream(Path::new(&stream.name)), "not a Unity stream node");
        let mut out = Vec::new();
        for (node, info) in bundle.nodes.iter().enumerate().filter(|(_, n)| !is_stream(Path::new(&n.name))) {
            let parsed = game.parsed(path, node).with_context(|| info.name.clone())?;
            out.extend(collect(&parsed, node, &stream.name, stream.size)?);
        }
        Ok(out)
    } else {
        let Some(owner) = owner(path) else { return Ok(Vec::new()) };
        collect(&game.parsed(&owner, 0)?, 0, &path.file_name().unwrap_or_default().to_string_lossy(), std::fs::metadata(path)?.len())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn exact_stream_name_and_bounds() -> anyhow::Result<()> {
        let owner = Path::new("resources.assets");
        assert!(matches_stream("archive:/CAB/CAB.resS", owner, "CAB.resS", 4, 12, 16)?);
        assert!(!matches_stream("wrong.resS", owner, "CAB.resS", 0, 16, 16)?);
        assert!(matches_stream("CAB.resS", owner, "CAB.resS", 5, 12, 16).is_err());
        assert!(matches_stream("CAB.resS", owner, "CAB.resS", u64::MAX, 12, 16).is_err());
        assert!(matches_stream("", owner, "resources.assets.resS", 0, 16, 16)?);
        assert!(!matches_stream("", owner, "resources.resource", 0, 16, 16)?);
        Ok(())
    }
}
