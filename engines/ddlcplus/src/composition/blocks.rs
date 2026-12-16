//! Version-specific serialized script schema, recovered from field metadata and checked to the object end.
use anyhow::{Context, Result, ensure};
use std::{collections::BTreeMap, sync::OnceLock};
use vnab_core::Task;
use vnab_unity::{TypeNode, Value};
use vnab_unity_browser::game::UnityGame;
pub(crate) fn list(value: &Value) -> &[Value] {
    if let Value::Arr(a) = value { a } else { &[] }
}
pub(crate) fn array<'a>(v: &'a Value, key: &str) -> &'a [Value] {
    v.get(key).map(list).unwrap_or_default()
}
pub(crate) fn text<'a>(v: &'a Value, key: &str) -> &'a str {
    v.get(key).and_then(Value::as_str).unwrap_or_default()
}
pub(crate) fn int(v: &Value, key: &str) -> i64 {
    v.get(key).and_then(Value::as_i64).unwrap_or(0)
}
/// Include image paths used directly by verified visual constructors, whose
/// prefabs need not appear in a LoadImage descriptor (e.g. im.Crop GUI art).
pub(super) fn image_keys(blocks: &BTreeMap<String, Value>) -> std::collections::HashSet<String> {
    let mut keys: std::collections::HashSet<_> = blocks.values().flat_map(|b| array(b, "images").iter().map(|v| text(v, "key").to_owned())).collect();
    for b in blocks.values() {
        for e in array(b, "expressions") {
            if let Some(e) = e.get("Expr") {
                for path in array(e, "constantStrings").iter().filter_map(Value::as_str).filter(|s| s.ends_with(".png")) {
                    if let Some(name) = path.rsplit('/').next().and_then(|n| n.split('.').next()) {
                        keys.insert(name.to_owned());
                    }
                }
            }
        }
    }
    keys
}
pub(crate) fn load(game: &UnityGame, task: &Task) -> Result<BTreeMap<String, Value>> {
    use vnab_core::engine::Game;
    let (_, dir) = crate::engine::resource_dir(game.root()).context("DDLC Plus data directory missing")?;
    let path = dir.join("sharedassets2.assets");
    let parsed = game.parsed(&path, 0)?;
    ensure!(parsed.ser.unity_version == "2019.4.20f1", "unsupported DDLC Plus script schema version");
    static TREE: OnceLock<TypeNode> = OnceLock::new();
    let tree = TREE.get_or_init(|| serde_json::from_str(include_str!("blocks_2019.json")).expect("validated DDLC Plus schema"));
    let mut tables = Vec::new();
    for object in &parsed.ser.objects {
        task.check()?;
        if parsed.ser.type_of(object).is_none_or(|t| t.class_id != 114) {
            continue;
        }
        let bytes = parsed.ser.object_bytes(&parsed.data, object)?;
        let Some(size) = bytes.get(28..32).and_then(|s| s.try_into().ok()).map(i32::from_le_bytes) else { continue };
        if size != 6 || bytes.get(32..38) != Some(b"Blocks") {
            continue;
        }
        let value = vnab_unity::read_object_exact(tree, bytes)?;
        let keys = array(&value, "blockkeys");
        let contents = array(&value, "blockcontents");
        ensure!(keys.len() == contents.len(), "DDLC Plus block table count mismatch");
        let mut result = BTreeMap::new();
        for (key, block) in keys.iter().zip(contents) {
            let key = key.as_str().context("invalid block key")?;
            ensure!(key == text(block, "label"), "block key/label mismatch");
            ensure!(result.insert(key.to_owned(), block.clone()).is_none(), "duplicate block label {key}");
        }
        tables.push(result);
    }
    ensure!(tables.len() == 1, "expected one verified DDLC Plus Blocks table, found {}", tables.len());
    Ok(tables.remove(0))
}
