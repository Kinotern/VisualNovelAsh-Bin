//! Literal story image loads supplement, but never rewrite, the native CG table.
use crate::{
    catalog::Catalog,
    lua::{self, Value},
};
use anyhow::{Result, ensure};
use std::collections::{BTreeMap, BTreeSet};
use vnab_core::Task;

#[derive(Default)]
pub(crate) struct Index {
    /// Exact resolved member -> scripts that explicitly load it.
    pub resources: BTreeMap<String, BTreeSet<String>>,
    pub problems: BTreeSet<String>,
}

pub(crate) fn is_test_script(name: &str) -> bool {
    name.rsplit('/').next().is_some_and(|file| file.to_ascii_lowercase().starts_with("test"))
}

fn image(catalog: &Catalog, record: &Value) -> Result<Option<String>> {
    let Some(path) = record.get("path").and_then(Value::text).and_then(|p| p.strip_prefix(":cg/")) else { return Ok(None) };
    let Some(file) = record.get("file").and_then(Value::text) else { return Ok(None) };
    ensure!(path.is_empty() || path.ends_with('/'), "CG folder must end with a slash");
    ensure!(
        path.trim_end_matches('/').split('/').all(|part| !matches!(part, "." | "..") && !part.contains(['\\', ':', '\0']))
            && !file.is_empty()
            && file.bytes().all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-' | b'.'))
            && !file.contains(".."),
        "unsafe CG path"
    );
    let base = format!("image/cg/{path}{file}");
    // Match the declared native image type; never search by a shortened filename.
    if let Some((_, ext)) = file.rsplit_once('.') {
        ensure!(matches!(ext, "ipt" | "png" | "jpg" | "jpeg"), "unsupported CG image extension");
        return Ok(Some(catalog.resolve(&base)?.name));
    }
    for ext in ["ipt", "png", "jpg", "jpeg"] {
        if let Ok(member) = catalog.resolve(&format!("{base}.{ext}")) {
            return Ok(Some(member.name));
        }
    }
    anyhow::bail!("CG image reference unmatched: {base}")
}

/// Caller opts in only for the sequel whose :cg/ mapping has been verified.
pub(crate) fn load(catalog: &Catalog, task: &Task) -> Result<Index> {
    let mut out = Index::default();
    let mut scripts: Vec<_> = catalog.names().filter(|n| n.starts_with("script/") && n.ends_with(".ast") && !is_test_script(n)).collect();
    scripts.sort();
    task.stage(tr!("整理剧情 CG", "Indexing story CG"), scripts.len() as u64);
    for name in scripts {
        task.check()?;
        let bytes = catalog.read(name, task)?;
        let source = vnab_core::encoding::decode(&bytes, vnab_core::encoding::Codepage::Utf8);
        match lua::commands(&source, "bg") {
            Ok(records) => {
                for record in records {
                    task.check()?;
                    match image(catalog, &record) {
                        Ok(Some(path)) => {
                            out.resources.entry(path.to_lowercase()).or_default().insert(name.to_owned());
                        }
                        Ok(None) => {}
                        Err(e) => {
                            out.problems.insert(format!("{name}: {e:#}"));
                        }
                    }
                }
            }
            Err(e) => {
                out.problems.insert(format!("{name}: {e:#}"));
            }
        }
        task.advance(1);
    }
    Ok(out)
}
