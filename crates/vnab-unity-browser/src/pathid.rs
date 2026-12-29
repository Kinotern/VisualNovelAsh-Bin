//! Scoped Unity PPtr discovery. Never treat a PathID as a global object identifier.
use anyhow::{Result, ensure};
use vnab_unity::{ObjectInfo, Value};

const MAX_REFERENCES: usize = 512;
const MAX_DEPTH: usize = 64;
const MAX_VALUES: usize = 100_000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Reference {
    pub field: String,
    pub file_id: i64,
    pub path_id: i64,
}

#[derive(Debug, Default)]
pub(super) struct References {
    pub entries: Vec<Reference>,
    pub truncated: bool,
    #[cfg(test)]
    visited: usize,
}

pub(super) fn label(name: Option<&str>, id: i64) -> String {
    match name.filter(|s| !s.is_empty()) {
        Some(name) if name != format!("PathID {id}") => format!("{name} · PathID {id}"),
        _ => format!("PathID {id}"),
    }
}

/// Display annotations never become part of the original export filename.
pub(super) struct Names {
    pub display: String,
    pub original: String,
}
impl Names {
    pub fn plain(name: String) -> Self {
        Self { display: name.clone(), original: name }
    }
    pub fn object(name: Option<&str>, id: i64) -> Self {
        Self { display: label(name, id), original: name.filter(|s| !s.is_empty()).map_or_else(|| format!("PathID {id}"), str::to_owned) }
    }
}

fn integer(value: &Value) -> Option<i64> {
    match value {
        Value::Int(n) => Some(*n),
        Value::UInt(n) => i64::try_from(*n).ok(),
        _ => None,
    }
}

pub(super) fn collect(value: &Value) -> References {
    fn visit(value: &Value, field: &str, depth: usize, visited: &mut usize, out: &mut References) {
        if depth > MAX_DEPTH || *visited >= MAX_VALUES || out.entries.len() >= MAX_REFERENCES {
            out.truncated = true;
            return;
        }
        *visited += 1;
        if let Some(file_id) = value.get("m_FileID").and_then(integer)
            && let Some(path_id) = value.get("m_PathID").and_then(integer)
        {
            out.entries.push(Reference { field: field.to_owned(), file_id, path_id });
            return;
        }
        // At the depth boundary, do not iterate a wide container whose children
        // would be rejected without consuming the visited-value budget.
        if depth == MAX_DEPTH && matches!(value, Value::Obj(fields) if !fields.is_empty())
            || depth == MAX_DEPTH && matches!(value, Value::Arr(items) if !items.is_empty())
        {
            out.truncated = true;
            return;
        }
        match value {
            Value::Obj(fields) => {
                for (name, value) in fields {
                    if *visited >= MAX_VALUES || out.entries.len() >= MAX_REFERENCES {
                        out.truncated = true;
                        break;
                    }
                    let path = if field.is_empty() { name.to_owned() } else { format!("{field}.{name}") };
                    visit(value, &path, depth + 1, visited, out);
                }
            }
            Value::Arr(values) => {
                for (i, value) in values.iter().enumerate() {
                    if *visited >= MAX_VALUES || out.entries.len() >= MAX_REFERENCES {
                        out.truncated = true;
                        break;
                    }
                    visit(value, &format!("{field}[{i}]"), depth + 1, visited, out);
                }
            }
            _ => {}
        }
    }
    let mut out = References::default();
    let mut visited = 0;
    visit(value, "", 0, &mut visited, &mut out);
    #[cfg(test)]
    {
        out.visited = visited;
    }
    out
}

/// Search only the object table of the resolved SerializedFile.
pub(super) fn object_index(objects: &[ObjectInfo], id: i64) -> Result<Option<usize>> {
    let mut matches = objects.iter().enumerate().filter(|(_, o)| o.path_id == id).map(|(i, _)| i);
    let first = matches.next();
    ensure!(matches.next().is_none(), "SerializedFile contains duplicate PathID {id}");
    Ok(first)
}

/// Prefer the declared node path; a basename is accepted only when unambiguous.
pub(super) fn external_node<'a>(nodes: impl Iterator<Item = (usize, &'a str)>, declared: &str) -> Result<Option<usize>> {
    let normalize = |name: &str| name.replace('\\', "/").trim_start_matches("archive:/").to_ascii_lowercase();
    let wanted = normalize(declared);
    let leaf = wanted.rsplit('/').next().unwrap_or(&wanted);
    let mut exact = Vec::new();
    let mut leaves = Vec::new();
    for (i, name) in nodes {
        let name = normalize(name);
        if name == wanted {
            exact.push(i);
        }
        if name.rsplit('/').next() == Some(leaf) {
            leaves.push(i);
        }
    }
    let matches = if exact.is_empty() { leaves } else { exact };
    ensure!(matches.len() <= 1, "Unity external node is ambiguous: {declared}");
    Ok(matches.first().copied())
}

use super::{Parsed, Place, UnityGame, class_media, quick_name};
use std::path::Path;
use vnab_core::browse::{Item, ItemKind, prop};

impl Parsed {
    pub(super) fn serialized_name(&self, node: usize) -> String {
        self.bundle.as_ref().and_then(|b| b.nodes.get(node)).map(|n| n.name.clone()).unwrap_or_else(|| self.path.display().to_string())
    }
}

fn reference_line(parsed: &Parsed, node: usize, reference: &Reference) -> String {
    let source = if reference.path_id == 0 {
        tr!("空引用", "Null reference").to_owned()
    } else if reference.file_id == 0 {
        match object_index(&parsed.ser.objects, reference.path_id) {
            Ok(Some(index)) => {
                let obj = &parsed.ser.objects[index];
                let name = quick_name(parsed.ser.object_bytes(&parsed.data, obj).unwrap_or(&[]));
                format!(
                    "{} · {}",
                    parsed.serialized_name(node),
                    name.as_deref().unwrap_or_else(|| parsed.ser.type_of(obj).map_or("Object", |t| vnab_unity::class_id::label(t.class_id)))
                )
            }
            Ok(None) => format!("{} · {}", parsed.serialized_name(node), tr!("未找到本地目标", "Local target not found")),
            Err(e) => format!("{e:#}"),
        }
    } else {
        reference
            .file_id
            .checked_sub(1)
            .and_then(|n| usize::try_from(n).ok())
            .and_then(|n| parsed.ser.externals.get(n))
            .cloned()
            .unwrap_or_else(|| tr!("无效 FileID", "Invalid FileID").into())
    };
    format!("{} → FileID {} / PathID {} · {source}", reference.field, reference.file_id, reference.path_id)
}

pub(super) fn reference_lines(parsed: &Parsed, node: usize, references: &References) -> Vec<String> {
    let mut lines: Vec<_> = references.entries.iter().map(|r| reference_line(parsed, node, r)).collect();
    if references.truncated {
        lines.push(tr!("引用列表已达到查看上限，结果可能不完整。", "Reference display limit reached; the list may be incomplete.").into());
    }
    lines
}

pub(super) fn reference_notes(parsed: &Parsed, node: usize, references: &References, notes: &mut Vec<String>) {
    if references.entries.is_empty() && !references.truncated {
        return;
    }
    notes.push(prop(tr!("对象引用", "Object references"), references.entries.len()));
    for r in references.entries.iter().take(64) {
        notes.push(prop("PPtr", reference_line(parsed, node, r)));
    }
    if references.truncated || references.entries.len() > 64 {
        notes.push(tr!("属性仅展示前 64 条对象引用。", "Properties show up to 64 object references.").into());
    }
}

impl UnityGame {
    pub(super) fn pathid_items(&self, path: &Path, node: usize) -> Result<Vec<Item>> {
        let parsed = self.parsed(path, node)?;
        Ok(parsed
            .ser
            .objects
            .iter()
            .enumerate()
            .map(|(index, obj)| {
                let names = Names::object(quick_name(parsed.ser.object_bytes(&parsed.data, obj).unwrap_or(&[])).as_deref(), obj.path_id);
                let class = parsed.ser.type_of(obj).map_or(-1, |t| t.class_id);
                self.named_item(path, Place::Object { node, index }, names, ItemKind::File, (u64::from(obj.size), None), class_media(class))
            })
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn ptr(file: i64, path: i64) -> Value {
        Value::Obj(vec![("m_FileID".into(), Value::Int(file)), ("m_PathID".into(), Value::Int(path))])
    }
    #[test]
    fn preserves_signed_ids_field_paths_and_null_pointers() {
        let value = Value::Obj(vec![("refs".into(), Value::Arr(vec![ptr(0, i64::MIN), ptr(2, -71), ptr(0, 0)]))]);
        let refs = collect(&value);
        assert_eq!(refs.entries[0], Reference { field: "refs[0]".into(), file_id: 0, path_id: i64::MIN });
        assert_eq!(refs.entries[1].file_id, 2);
        assert_eq!(refs.entries[1].path_id, -71);
        assert_eq!(refs.entries[2].path_id, 0);
        assert!(!refs.truncated);
        assert_eq!(label(Some("face"), -71), "face · PathID -71");
        assert_eq!(label(None, i64::MIN), "PathID -9223372036854775808");
        assert_eq!(label(Some("PathID -71"), -71), "PathID -71");
    }
    #[test]
    fn pointer_walk_is_bounded_and_ignores_non_integer_ids() {
        let refs = collect(&Value::Arr((0..600).map(|n| ptr(0, n)).collect()));
        assert_eq!(refs.entries.len(), MAX_REFERENCES);
        assert!(refs.truncated);
        let mut deep = ptr(0, 1);
        for _ in 0..70 {
            deep = Value::Arr(vec![deep]);
        }
        assert!(collect(&deep).truncated);
        let mut wide = vec![Value::Null; MAX_VALUES];
        wide.push(ptr(0, 1));
        let refs = collect(&Value::Arr(wide));
        assert!(refs.entries.is_empty());
        assert!(refs.truncated);
        assert!(collect(&Value::Obj(vec![("m_FileID".into(), Value::Int(0)), ("m_PathID".into(), Value::Float(1.5))])).entries.is_empty());
    }
    #[test]
    fn depth_boundary_does_not_walk_wide_children_or_truncate_scalars() {
        let mut wide = Value::Arr(vec![Value::Null; MAX_VALUES + 1]);
        for _ in 0..MAX_DEPTH {
            wide = Value::Arr(vec![wide]);
        }
        let refs = collect(&wide);
        assert!(refs.truncated);
        assert_eq!(refs.visited, MAX_DEPTH + 1);
        let mut leaf = Value::Int(1);
        for _ in 0..MAX_DEPTH {
            leaf = Value::Arr(vec![leaf]);
        }
        assert!(!collect(&leaf).truncated);
    }
    #[test]
    fn identical_path_ids_are_resolved_only_in_the_selected_file() -> Result<()> {
        let a = [ObjectInfo { path_id: -7, start: 4, size: 2, type_id: 0 }];
        let b = [ObjectInfo { path_id: 8, start: 5, size: 2, type_id: 0 }, ObjectInfo { path_id: -7, start: 9, size: 2, type_id: 0 }];
        assert_eq!(object_index(&a, -7)?, Some(0));
        assert_eq!(object_index(&b, -7)?, Some(1));
        assert_eq!(object_index(&a, 8)?, None);
        assert!(object_index(&[a[0], a[0]], -7).is_err());
        Ok(())
    }
    #[test]
    fn virtual_groups_and_file_node_scopes_have_distinct_keys() {
        use super::super::{Place, location_key};
        let a = Path::new("first.assets");
        let b = Path::new("second.assets");
        let places = [Place::Class { node: 0, id: 28 }, Place::PathIds(0), Place::Object { node: 0, index: 0 }];
        let keys: std::collections::BTreeSet<_> = places.into_iter().map(|p| location_key("unity", a, p)).collect();
        assert_eq!(keys.len(), places.len());
        assert_ne!(location_key("unity", a, places[2]), location_key("unity", b, places[2]));
        assert_ne!(location_key("unity", a, places[2]), location_key("unity", a, Place::Object { node: 1, index: 0 }));
    }
    struct NamingEngine;
    static NAMING_ENGINE: NamingEngine = NamingEngine;
    static NAMING_ADAPTER: crate::Adapter = crate::Adapter {
        engine: &NAMING_ENGINE,
        resource_dir: |_| None,
        gallery_paths: |_, _| Ok(Vec::new()),
        classify: |_, _, _, _, _| (vnab_core::engine::Shelf::Other, String::new()),
        crypto: &[],
        compiled_text: None,
        gallery: |_, _| anyhow::bail!("gallery not used by naming regression"),
        include_textures: false,
    };
    impl vnab_core::engine::Engine for NamingEngine {
        fn id(&self) -> &'static str {
            "unity-naming-test"
        }
        fn name(&self) -> &'static str {
            "Unity naming test"
        }
        fn description(&self) -> String {
            String::new()
        }
        fn layout_evidence(&self, _: &Path) -> Result<Option<String>> {
            Ok(None)
        }
        fn open(&self, _: &Path) -> Result<std::sync::Arc<dyn vnab_core::engine::Game>> {
            anyhow::bail!("not used")
        }
        fn support(&self) -> vnab_core::engine::Support {
            Default::default()
        }
        fn run(&self, _: &[String], _: &vnab_core::Task) -> Result<()> {
            Ok(())
        }
        fn help(&self) -> String {
            String::new()
        }
        fn menu(&self) -> Vec<vnab_core::engine::MenuEntry> {
            Vec::new()
        }
    }

    #[test]
    fn object_display_annotations_never_change_export_names_in_any_entry() -> Result<()> {
        let dir = std::env::temp_dir().join(format!("vnab-pathid-name-{}", std::process::id()));
        std::fs::create_dir_all(&dir)?;
        for (i, original) in ["uisel.tjs.compiled", "face · PathID 123.png", "PathID -7"].into_iter().enumerate() {
            let path = dir.join(format!("{i}.assets"));
            std::fs::write(&path, serialized_fixture(original, -7, &[]))?;
            let game = UnityGame::new(&dir, &NAMING_ADAPTER);
            let class = game.object_items(&path, 0, 49)?.remove(0);
            let all = game.pathid_items(&path, 0)?.remove(0);
            let stream = game.stream_item(crate::streams::Entry { path: path.clone(), node: 0, index: 0, class_id: 49, name: original.into(), size: 8 })?;
            for item in [&class, &all, &stream] {
                assert!(item.name.contains("PathID -7"));
                assert_eq!(item.loc.file_name(), original);
                assert_eq!(item.loc.raw_name(), original);
                assert_eq!(item.loc.key(), class.loc.key());
                if original.ends_with(".compiled") {
                    assert_eq!(Path::new(&item.loc.raw_name()).extension().unwrap(), "compiled");
                }
            }
            let loc = game.object_loc(&path, 0, 0);
            assert_eq!(loc.file_name(), original);
            assert_eq!(loc.raw_name(), original);
            assert_eq!(loc.key(), class.loc.key());
            std::fs::remove_file(path)?;
        }
        // The fallback does not read a nonexistent file just to construct a loc.
        let game = UnityGame::new(&dir, &NAMING_ADAPTER);
        assert_eq!(game.object_loc(&dir.join("absent.assets"), 0, 0).file_name(), "object");
        std::fs::remove_dir(dir)?;
        Ok(())
    }
    fn serialized_fixture(name: &str, id: i64, externals: &[&str]) -> Vec<u8> {
        let mut payload = (name.len() as u32).to_le_bytes().to_vec();
        payload.extend_from_slice(name.as_bytes());
        while !payload.len().is_multiple_of(4) {
            payload.push(0);
        }
        payload.extend_from_slice(&0u32.to_le_bytes());
        let mut raw = vec![0; 20];
        raw.extend_from_slice(b"2019.4.20f1\0");
        raw.extend_from_slice(&0u32.to_le_bytes());
        raw.push(0); // no type tree
        raw.extend_from_slice(&1i32.to_le_bytes());
        raw.extend_from_slice(&49i32.to_le_bytes());
        raw.push(0);
        raw.extend_from_slice(&(-1i16).to_le_bytes());
        raw.extend_from_slice(&[0; 16]);
        raw.extend_from_slice(&1i32.to_le_bytes());
        while !raw.len().is_multiple_of(4) {
            raw.push(0);
        }
        raw.extend_from_slice(&id.to_le_bytes());
        raw.extend_from_slice(&0u32.to_le_bytes());
        raw.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        raw.extend_from_slice(&0i32.to_le_bytes());
        raw.extend_from_slice(&0i32.to_le_bytes()); // script references
        raw.extend_from_slice(&(externals.len() as i32).to_le_bytes());
        for external in externals {
            raw.push(0);
            raw.extend_from_slice(&[0; 16]);
            raw.extend_from_slice(&0i32.to_le_bytes());
            raw.extend_from_slice(external.as_bytes());
            raw.push(0);
        }
        let metadata = (raw.len() - 20) as u32;
        raw.resize(256, 0);
        raw.extend_from_slice(&payload);
        let size = raw.len() as u32;
        raw[..4].copy_from_slice(&metadata.to_be_bytes());
        raw[4..8].copy_from_slice(&size.to_be_bytes());
        raw[8..12].copy_from_slice(&17u32.to_be_bytes());
        raw[12..16].copy_from_slice(&256u32.to_be_bytes());
        raw
    }
    fn bundle_fixture(nodes: &[(&str, Vec<u8>)]) -> Vec<u8> {
        let mut data = Vec::new();
        let mut info = vec![0; 16];
        let length = nodes.iter().map(|(_, bytes)| bytes.len()).sum::<usize>() as u32;
        info.extend_from_slice(&1u32.to_be_bytes());
        info.extend_from_slice(&length.to_be_bytes());
        info.extend_from_slice(&length.to_be_bytes());
        info.extend_from_slice(&0u16.to_be_bytes());
        info.extend_from_slice(&(nodes.len() as u32).to_be_bytes());
        for (name, bytes) in nodes {
            info.extend_from_slice(&(data.len() as u64).to_be_bytes());
            info.extend_from_slice(&(bytes.len() as u64).to_be_bytes());
            info.extend_from_slice(&0u32.to_be_bytes());
            info.extend_from_slice(name.as_bytes());
            info.push(0);
            data.extend_from_slice(bytes);
        }
        let mut raw = b"UnityFS\0".to_vec();
        raw.extend_from_slice(&6u32.to_be_bytes());
        raw.extend_from_slice(b"5.x.x\x002019.4.20f1\0");
        let at = raw.len();
        raw.extend_from_slice(&0u64.to_be_bytes());
        raw.extend_from_slice(&(info.len() as u32).to_be_bytes());
        raw.extend_from_slice(&(info.len() as u32).to_be_bytes());
        raw.extend_from_slice(&0x40u32.to_be_bytes());
        raw.extend_from_slice(&info);
        raw.extend_from_slice(&data);
        let size = raw.len() as u64;
        raw[at..at + 8].copy_from_slice(&size.to_be_bytes());
        raw
    }
    #[test]
    fn external_file_id_uses_own_bundle_before_sibling_and_keeps_local_ids_local() -> Result<()> {
        let dir = std::env::temp_dir().join(format!("vnab-pathid-scope-{}", std::process::id()));
        std::fs::create_dir_all(&dir)?;
        let file = dir.join("scoped.bundle");
        let bytes = bundle_fixture(&[
            ("CAB-source", serialized_fixture("local", -7, &["archive:/CAB-target"])),
            ("CAB-target", serialized_fixture("bundle target", -7, &[])),
        ]);
        std::fs::write(&file, bytes)?;
        let decoy = dir.join("CAB-target");
        std::fs::write(&decoy, serialized_fixture("sibling decoy", -7, &[]))?;
        let parsed = super::super::parsed_at(&std::sync::Arc::new(std::sync::Mutex::new(None)), &file, 0, &[])?;
        let refs = References {
            entries: vec![
                Reference { field: "local".into(), file_id: 0, path_id: -7 },
                Reference { field: "external".into(), file_id: 1, path_id: -7 },
                Reference { field: "missing".into(), file_id: 0, path_id: 99 },
                Reference { field: "invalid".into(), file_id: i64::MIN, path_id: 99 },
                Reference { field: "null".into(), file_id: 0, path_id: 0 },
            ],
            ..Default::default()
        };
        let lines = reference_lines(&parsed, 0, &refs);
        assert!(lines[0].contains("CAB-source · local"));
        assert!(lines[1].contains("archive:/CAB-target"));
        assert!(lines[3].contains("FileID -9223372036854775808"));
        assert!(lines[4].contains("PathID 0"));
        assert!(parsed.externals.lock().unwrap().is_empty(), "reference reporting must not load external files");
        let (resolved, node) = parsed.external_file(1)?.expect("external target");
        let index = object_index(&resolved.ser.objects, -7)?.expect("target PathID");
        assert_eq!(node, 1);
        assert_eq!(resolved.path, file);
        let object = &resolved.ser.objects[index];
        assert_eq!(quick_name(resolved.ser.object_bytes(&resolved.data, object)?).as_deref(), Some("bundle target"));
        assert!(parsed.external_file(0)?.is_none());
        let index = object_index(&parsed.ser.objects, -7)?.expect("local PathID");
        assert_eq!(quick_name(parsed.ser.object_bytes(&parsed.data, &parsed.ser.objects[index])?).as_deref(), Some("local"));
        assert!(parsed.external_file(i64::MIN).is_err());
        assert!(parsed.external_file(2).is_err());
        std::fs::remove_file(file)?;
        std::fs::remove_file(decoy)?;
        std::fs::remove_dir(dir)?;
        Ok(())
    }
    #[test]
    fn external_node_prefers_exact_paths_and_rejects_ambiguous_leaves() -> Result<()> {
        let nodes = [(0, "first/CAB-face"), (1, "second/CAB-face"), (2, "CAB-other")];
        assert_eq!(external_node(nodes.into_iter(), "archive:/second/CAB-face")?, Some(1));
        assert_eq!(external_node(nodes.into_iter(), "CAB-other")?, Some(2));
        assert_eq!(external_node(nodes.into_iter(), "missing")?, None);
        assert!(external_node(nodes.into_iter(), "CAB-face").is_err());
        Ok(())
    }
}
