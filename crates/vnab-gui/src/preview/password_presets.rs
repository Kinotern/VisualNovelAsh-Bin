//! Manually selected labels. Named archive records retain their scope; blank
//! labels can be filled locally without modifying the distributed template.

use std::fs::File;
use std::io::{ErrorKind, Read};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Deserializer};
use zeroize::Zeroizing;

const MAX_BYTES: u64 = 128 * 1024;
const MAX_ENTRIES: usize = 64;

#[derive(Clone, Copy, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub(super) enum Layer {
    #[default]
    Member,
    Directory,
}

#[derive(Deserialize)]
struct Book {
    version: u32,
    entries: Vec<Record>,
}

#[derive(Deserialize)]
struct Record {
    label: String,
    #[serde(default)]
    archive: String,
    #[serde(default)]
    carrier: String,
    #[serde(default)]
    layer: Layer,
    #[serde(default, deserialize_with = "read_secret")]
    password: Zeroizing<String>,
}

fn read_secret<'de, D: Deserializer<'de>>(d: D) -> Result<Zeroizing<String>, D::Error> {
    String::deserialize(d).map(Zeroizing::new)
}

pub(super) struct Preset {
    pub label: String,
    password: Option<Zeroizing<String>>,
    pub reusable: bool,
}

impl Preset {
    pub fn password(&self) -> Option<&str> {
        self.password.as_ref().map(|p| p.as_str())
    }
}

fn parse(bytes: &[u8], archive: &str, carrier: &str, layer: Layer) -> Result<Vec<Preset>, ()> {
    // Parser diagnostics may echo malformed string fields. Do not propagate them to logs or UI.
    let book: Book = serde_json::from_slice(bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes)).map_err(|_| ())?;
    if book.version != 1 || book.entries.len() > MAX_ENTRIES {
        return Err(());
    }
    let mut result = Vec::new();
    for row in book.entries {
        if row.label.trim().is_empty() || row.label.chars().count() > 80 || row.label.chars().any(char::is_control) {
            continue;
        }
        let reusable = row.archive.is_empty() && row.carrier.is_empty();
        if !reusable && (layer != row.layer || (!row.archive.is_empty() && archive != row.archive) || (!row.carrier.is_empty() && carrier != row.carrier)) {
            continue;
        }
        if row.password.len() > 1024 || row.password.contains(['\r', '\n', '\0']) {
            continue;
        }
        result.push(Preset { label: row.label, password: (!row.password.is_empty()).then_some(row.password), reusable });
    }
    Ok(result)
}

fn paths() -> Result<(PathBuf, PathBuf), ()> {
    #[cfg(test)]
    if let Some(fixture) = std::env::var_os("VNAB_TEST_PSWBOOK") {
        let template = PathBuf::from(fixture);
        return Ok((template, std::env::temp_dir().join(format!("pswbook-test-{}.json", std::process::id()))));
    }
    let exe = std::env::current_exe().map_err(|_| ())?;
    let root = exe.parent().ok_or(())?;
    let book = root.join("PSWBook");
    #[cfg(all(windows, feature = "agent-debug"))]
    if let Some(dir) = crate::agent_debug::SESSION.get() {
        return Ok((book.join("entries.json"), dir.join("local.json")));
    }
    let actual = book.canonicalize().unwrap_or_else(|_| book.clone());
    // Project builds recreate Release. Keep the personal override outside that
    // tree; collect-dist copies only entries.json and README.md.
    let local_dir = actual
        .parent()
        .filter(|p| p.file_name().is_some_and(|n| n.eq_ignore_ascii_case("Release")))
        .and_then(Path::parent)
        .filter(|p| p.join("crates/vnab-gui/Cargo.toml").is_file())
        .map_or_else(|| book.clone(), |project| project.join("third_party/PSWBook"));
    Ok((book.join("entries.json"), local_dir.join("local.json")))
}

fn read_data(path: &Path) -> Result<Option<Zeroizing<Vec<u8>>>, ()> {
    let input = match File::open(path) {
        Ok(input) => input,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(()),
    };
    let mut data = Zeroizing::new(Vec::new());
    input.take(MAX_BYTES + 1).read_to_end(&mut data).map_err(|_| ())?;
    if data.len() as u64 > MAX_BYTES {
        return Err(());
    }
    Ok(Some(data))
}

#[derive(Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
struct LocalEntry {
    label: String,
    #[serde(deserialize_with = "read_secret", serialize_with = "write_secret")]
    password: Zeroizing<String>,
}

fn write_secret<S: serde::Serializer>(password: &Zeroizing<String>, serializer: S) -> Result<S::Ok, S::Error> {
    serializer.serialize_str(password)
}

fn read_local(path: &Path) -> Result<Vec<LocalEntry>, ()> {
    let Some(data) = read_data(path)? else { return Ok(Vec::new()) };
    let entries: Vec<LocalEntry> = serde_json::from_slice(data.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&data)).map_err(|_| ())?;
    if entries.len() > MAX_ENTRIES || entries.iter().any(|r| r.password.len() > 1024 || r.password.contains(['\r', '\n', '\0'])) {
        return Err(());
    }
    Ok(entries)
}

pub(super) fn load(archive: &str, carrier: &str, layer: Layer) -> Result<Vec<Preset>, ()> {
    let (template, local) = paths()?;
    let mut rows = match read_data(&template)? {
        Some(source) => parse(&source, archive, carrier, layer)?,
        None => {
            ["0d000721", "acgs", "game", "摸摸鱼ACG", "绮梦"].into_iter().map(|label| Preset { label: label.into(), password: None, reusable: true }).collect()
        }
    };
    for entry in read_local(&local)? {
        if let Some(row) = rows.iter_mut().find(|p| p.reusable && p.label == entry.label) {
            row.password = (!entry.password.is_empty()).then_some(entry.password);
        }
    }
    Ok(rows)
}

/// Only a separate explicit save action writes the personal book. Enter never saves.
pub(super) fn save(row: &mut Preset, password: &str) -> Result<(), ()> {
    if !row.reusable || password.is_empty() || password.len() > 1024 || password.contains(['\r', '\n', '\0']) {
        return Err(());
    }
    let (_, local) = paths()?;
    let mut entries = read_local(&local)?;
    let value = Zeroizing::new(password.to_owned());
    if let Some(entry) = entries.iter_mut().find(|entry| entry.label == row.label) {
        entry.password = value.clone();
    } else if entries.len() < MAX_ENTRIES {
        entries.push(LocalEntry { label: row.label.clone(), password: value.clone() });
    } else {
        return Err(());
    }
    let bytes = Zeroizing::new(serde_json::to_vec_pretty(&entries).map_err(|_| ())?);
    if bytes.len() as u64 > MAX_BYTES {
        return Err(());
    }
    vnab_core::fsx::write(&local, &bytes).map_err(|_| ())?;
    row.password = Some(value);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reusable_label_needs_no_archive_name_and_scoped_values_stay_restricted() -> Result<(), ()> {
        let json = r#"{"version":1,"entries":[
            {"label":"game","password":"fixture-only"},
            {"label":"hidden","archive":"other.zip","password":"other"},
            {"label":"blank","password":""}
        ]}"#;
        let entries = parse(json.as_bytes(), "different.zip", "new.mp4", Layer::Member)?;
        assert_eq!(entries.len(), 2);
        assert!(entries[0].reusable);
        assert_eq!(entries[0].password(), Some("fixture-only"));
        assert_eq!(entries[1].password(), None);
        Ok(())
    }

    #[test]
    fn empty_labels_are_ordered_and_passwords_only_belong_to_the_matching_layer() -> Result<(), ()> {
        let json = r#"{"version":1,"entries":[
            {"label":"0d000721","password":""},
            {"label":"acgs","archive":"inner.zip","layer":"member","password":"fixture-only"},
            {"label":"game"},
            {"label":"摸摸鱼ACG","archive":"inner.zip","layer":"directory","password":"fixture-directory"},
            {"label":"绮梦","archive":"inner.zip","carrier":"different.mp4","password":"fixture-other"}
        ]}"#;
        let entries = parse(json.as_bytes(), "inner.zip", "cover.mp4", Layer::Member)?;
        assert_eq!(entries.iter().map(|p| p.label.as_str()).collect::<Vec<_>>(), ["0d000721", "acgs", "game"]);
        assert!(entries[0].password().is_none());
        assert_eq!(entries[1].password(), Some("fixture-only"));
        assert!(entries[2].password().is_none());
        let entries = parse(json.as_bytes(), "inner.zip", "different.mp4", Layer::Directory)?;
        assert_eq!(entries.iter().map(|p| p.label.as_str()).collect::<Vec<_>>(), ["0d000721", "game", "摸摸鱼ACG"]);
        assert_eq!(entries[2].password(), Some("fixture-directory"));
        let entries = parse(json.as_bytes(), "not-the-package.zip", "cover.mp4", Layer::Member)?;
        assert!(entries.iter().all(|p| p.password().is_none()));
        Ok(())
    }
}
