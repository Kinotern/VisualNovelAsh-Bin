//! Read-only installation probes for classification and gallery performance.
use super::*;
use vnab_unity::{self as unity, Value};

fn fields(value: &Value, path: &str, depth: usize) {
    if depth > 5 {
        return;
    }
    match value {
        Value::Obj(items) => {
            for (name, child) in items.iter().take(45) {
                fields(child, &format!("{path}.{name}"), depth + 1);
            }
        }
        Value::Arr(items) => {
            println!("{path}: [{} entries]", items.len());
            for (i, child) in items.iter().take(2).enumerate() {
                fields(child, &format!("{path}[{i}]"), depth + 1)
            }
        }
        Value::Bytes(b) => println!("{path}: {} bytes", b.len()),
        Value::Str(s) => println!("{path}: {}", s.chars().take(180).collect::<String>()),
        other => println!("{path}: {other:?}"),
    }
}
#[test]
#[ignore = "requires VNAB_TRICOLOUR; reads representative plain Unity image declarations"]
fn audit_image_declarations() -> Result<()> {
    let parent = PathBuf::from(std::env::var("VNAB_TRICOLOUR")?);
    for (title, inner, names) in [
        ("TricolourLovestoryCE", "TricolourLovestory", vec!["ev01", "chiguo-a", "phone"]),
        ("TricolourLovestoryFuturo", "TricolourLovestoryFuturo", vec!["d2-cg1-2"]),
    ] {
        let root = parent.join(title);
        let game = UnityGame::new(&root, &ADAPTER);
        for name in names {
            let path = root.join(format!("{title}_Data/StreamingAssets/{inner}/Windows/texture/character/{name}.asset"));
            let bundle = vnab_unity_browser::bundle::Bundle::open(&path, &[])?;
            for (node, item) in bundle.nodes.iter().enumerate() {
                if item.name.ends_with(".resS") || item.name.ends_with(".resource") {
                    continue;
                }
                let parsed = game.parsed(&path, node)?;
                println!("SOURCE {title}/{name}: {} serialized bytes", parsed.data.len());
                for object in &parsed.ser.objects {
                    let ty = parsed.ser.type_of(object).context("type")?;
                    let raw = parsed.ser.object_bytes(&parsed.data, object)?;
                    println!("OBJECT {} class {} name {:?}", object.path_id, ty.class_id, vnab_unity_browser::game::quick_name(raw));
                    if ![114, 115, 142].contains(&ty.class_id) {
                        continue;
                    }
                    if let Some(tree) = ty.node.as_ref() {
                        let value = unity::read_object(tree, raw)?;
                        fields(&value, "", 0);
                    }
                }
            }
        }
        let parsed = game.parsed(&root.join(format!("{title}_Data/resources.assets")), 0)?;
        let names: Vec<_> = parsed
            .ser
            .objects
            .iter()
            .filter(|o| parsed.ser.type_of(o).is_some_and(|t| t.class_id == 49))
            .filter_map(|o| parsed.ser.object_bytes(&parsed.data, o).ok().and_then(vnab_unity_browser::game::quick_name))
            .collect();
        println!("TEXT ASSETS {title}: {names:?}");
    }
    Ok(())
}

#[test]
#[ignore = "requires VNAB_TRICOLOUR; bounded ordinary scenario metadata probe"]
fn audit_scenario_settings() -> Result<()> {
    let parent = PathBuf::from(std::env::var("VNAB_TRICOLOUR")?);
    for (title, inner, file) in [
        ("TricolourLovestoryCE", "TricolourLovestory", "tricolourlovestory.scenarios.asset"),
        ("TricolourLovestoryFuturo", "TricolourLovestoryFuturo", "tricolourlovestoryfutoro.scenarios.asset"),
    ] {
        let root = parent.join(title);
        let game = UnityGame::new(&root, &ADAPTER);
        let path = root.join(format!("{title}_Data/StreamingAssets/{inner}/Windows/{file}"));
        let bundle = vnab_unity_browser::bundle::Bundle::open(&path, &[])?;
        for (node, item) in bundle.nodes.iter().enumerate() {
            if item.name.ends_with(".resS") || item.name.ends_with(".resource") {
                continue;
            }
            let parsed = game.parsed(&path, node)?;
            println!("SCENARIO {title}: {} bytes {} objects", parsed.data.len(), parsed.ser.objects.len());
            for object in &parsed.ser.objects {
                let ty = parsed.ser.type_of(object).context("type")?;
                let raw = parsed.ser.object_bytes(&parsed.data, object)?;
                println!("OBJ {} class {} name {:?}", object.path_id, ty.class_id, vnab_unity_browser::game::quick_name(raw));
                if ty.class_id == 49 {
                    let bytes = vnab_unity_browser::game::text_asset_payload(raw)?;
                    println!("TEXT {} bytes prefix {}", bytes.len(), String::from_utf8_lossy(&bytes[..bytes.len().min(120)]));
                }
                if ty.class_id == 114
                    && let Some(tree) = ty.node.as_ref()
                {
                    let value = unity::read_object(tree, raw)?;
                    fields(&value, "", 0);
                    if let Some(Value::Arr(sheets)) = value.get("sheets") {
                        for v in sheets {
                            println!("SHEET {:?}", v.get("name"));
                        }
                    }
                }
            }
        }
        for entry in std::fs::read_dir(root.join(format!("{title}_Data")))? {
            let path = entry?.path();
            if path.extension().is_none_or(|e| e != "assets") {
                continue;
            }
            let parsed = game.parsed(&path, 0)?;
            for object in &parsed.ser.objects {
                if !parsed.ser.type_of(object).is_some_and(|t| t.class_id == 49) {
                    continue;
                }
                let raw = parsed.ser.object_bytes(&parsed.data, object)?;
                let name = vnab_unity_browser::game::quick_name(raw).unwrap_or_default();
                if name.to_ascii_lowercase().contains("cg") || name.to_ascii_lowercase().contains("character") {
                    let text = vnab_unity_browser::game::text_asset_payload(raw)?;
                    println!(
                        "CONFIG {} PathID {} name {name} {}",
                        path.file_name().unwrap_or_default().to_string_lossy(),
                        object.path_id,
                        String::from_utf8_lossy(&text)
                    );
                }
            }
        }
    }
    Ok(())
}

#[test]
#[ignore = "requires VNAB_TRICOLOUR; prints only Character/Texture setting grids"]
fn audit_setting_rows() -> Result<()> {
    use vnab_unity_browser::metadata::SourceMetadata;
    let parent = PathBuf::from(std::env::var("VNAB_TRICOLOUR")?);
    for (title, inner, file) in [
        ("TricolourLovestoryCE", "TricolourLovestory", "tricolourlovestory.scenarios.asset"),
        ("TricolourLovestoryFuturo", "TricolourLovestoryFuturo", "tricolourlovestoryfutoro.scenarios.asset"),
    ] {
        let path = parent.join(title).join(format!("{title}_Data/StreamingAssets/{inner}/Windows/{file}"));
        let b = vnab_unity_browser::bundle::Bundle::open(&path, &[])?;
        for (node, n) in b.nodes.iter().enumerate() {
            if n.name.ends_with(".resS") {
                continue;
            }
            let meta = SourceMetadata::open(&path, node, &[])?;
            for (index, obj) in meta.ser.objects.iter().enumerate() {
                let Some(ty) = meta.ser.type_of(obj) else { continue };
                let Some(tree) = &ty.node else { continue };
                if !tree.children.iter().any(|c| c.name == "settingList") {
                    continue;
                }
                let raw = meta.object_bytes(index, 8 * 1024 * 1024)?;
                let v = unity::read_object(tree, &raw)?;
                for g in v.get("settingList").map(crate::catalog::array).unwrap_or(&[]) {
                    let name = crate::catalog::text(g, "name");
                    if !name.ends_with(":Character") && !name.ends_with(":Texture") {
                        continue;
                    }
                    println!("GRID {title} {name} header {:?}", g.get("headerRow"));
                    let rows = g.get("rows").map(crate::catalog::array).unwrap_or(&[]);
                    if name.ends_with(":Character") {
                        let mut names = std::collections::BTreeSet::new();
                        for row in rows.iter().skip(1) {
                            let cells = row.get("strings").map(crate::catalog::array).unwrap_or(&[]);
                            let who = cells.first().and_then(Value::as_str).unwrap_or("");
                            let file = cells.get(9).and_then(Value::as_str).unwrap_or("");
                            let kind = cells.get(11).and_then(Value::as_str).unwrap_or("");
                            if !file.is_empty() {
                                names.insert((who, file, kind));
                            }
                        }
                        println!("CHARACTER SOURCES {title}: {names:?}");
                    }
                    for row in rows.iter().take(14) {
                        let columns: Vec<_> = row.get("strings").map(crate::catalog::array).unwrap_or(&[]).iter().map(|s| s.as_str().unwrap_or("")).collect();
                        println!("ROW {:?}: {columns:?}", row.get("rowIndex"));
                    }
                }
            }
        }
    }
    Ok(())
}

#[test]
#[ignore = "requires VNAB_CATBOYS; captures matching embedded built-in schemas"]
fn catboys_builtin_schema_sources() -> Result<()> {
    let root = PathBuf::from(std::env::var("VNAB_CATBOYS")?);
    let data = data_dir(&root)?.context("Catboys Data")?;
    let task = Task::silent();
    let mut found = std::collections::BTreeMap::new();
    for path in discovery::files(&data, &task)? {
        if !vnab_unity_browser::game::is_bundle(&path, &[]) {
            continue;
        }
        let b = vnab_unity_browser::bundle::Bundle::open(&path, &[])?;
        for (i, n) in b.nodes.iter().enumerate() {
            if n.name.ends_with(".resS") || n.name.ends_with(".resource") {
                continue;
            }
            let m = vnab_unity_browser::metadata::SourceMetadata::open_gallery(&path, i, &[], &task)?;
            assert_eq!(m.ser.unity_version, "2019.4.28f1");
            for ty in &m.ser.types {
                if matches!(ty.class_id, 28 | 49 | 83 | 213) && ty.node.is_some() {
                    let json = serde_json::to_value(ty)?;
                    if let Some(old) = found.get(&ty.class_id) {
                        assert_eq!(old, &json);
                    } else {
                        println!("type {} at {}", ty.class_id, path.display());
                        found.insert(ty.class_id, json);
                    }
                }
            }
        }
    }
    if let Some(p) = std::env::var_os("VNAB_CATBOYS_SCHEMAS") {
        std::fs::write(p, serde_json::to_string_pretty(&found.into_values().collect::<Vec<_>>())? + "\n")?;
    }
    Ok(())
}
