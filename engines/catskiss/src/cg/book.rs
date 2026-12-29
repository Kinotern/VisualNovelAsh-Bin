//! Serialized Utage tables; original rows retained for precise diagnostics.
use super::expr::{Scalar, Vars};
use anyhow::{Context, Result, ensure};
use std::collections::BTreeMap;
use vnab_core::{Task, engine::Game};
use vnab_unity_browser::{game::UnityGame, tables::Grid};
#[derive(Clone, Debug)]
pub(super) struct Line {
    pub grid: String,
    pub row: usize,
    pub cells: Vec<String>,
}
impl Line {
    pub fn cell(&self, n: usize) -> &str {
        self.cells.get(n).map_or("", String::as_str)
    }
    pub fn origin(&self) -> String {
        format!("{} / row {} / {}", self.grid, self.row + 1, self.cell(0))
    }
    pub fn text(&self) -> String {
        let translated = self.cell(if vnab_core::i18n::zh() { 14 } else { 12 });
        let text = if translated.is_empty() { self.cell(8) } else { translated };
        text.chars().take(512).collect()
    }
}
#[derive(Default)]
pub(super) struct Book {
    pub lines: Vec<Line>,
    pub labels: BTreeMap<(String, String), usize>,
    pub global: BTreeMap<String, Vec<usize>>,
    pub settings: Vec<Grid>,
    pub defaults: Vars,
}
impl Book {
    pub fn read(game: &UnityGame, task: &Task) -> Result<Self> {
        let (_, dir) = (game.adapter.resource_dir)(game.root()).context("resource directory")?;
        let path = dir.join("StreamingAssets/CatKissDialogue/Windows/catkissdialogue.scenarios.asset");
        let bundle = vnab_unity_browser::bundle::Bundle::open(&path, &[])?;
        let mut grids = Vec::new();
        for (node, info) in bundle.nodes.iter().enumerate() {
            task.check()?;
            if info.name.ends_with(".resS") || info.name.ends_with(".resource") {
                continue;
            }
            let parsed = game.parsed(&path, node)?;
            for object in &parsed.ser.objects {
                let Some(ty) = parsed.ser.type_of(object).filter(|t| t.class_id == 114) else { continue };
                let Some(tree) = &ty.node else { continue };
                let value = vnab_unity::read_object(tree, parsed.ser.object_bytes(&parsed.data, object)?)?;
                if let Some(found) = vnab_unity_browser::tables::grids(&value) {
                    grids.extend(found);
                }
            }
        }
        Self::from_grids(grids)
    }
    pub fn from_grids(grids: Vec<Grid>) -> Result<Self> {
        let mut out = Self::default();
        for grid in grids {
            if grid.rows.first().and_then(|r| r.first()).is_some_and(|s| s == "Command") {
                for (row, cells) in grid.rows.into_iter().enumerate().skip(1) {
                    let line = Line { grid: grid.name.clone(), row, cells };
                    if let Some(name) = line.cell(0).strip_prefix('*') {
                        let key = (grid.name.clone(), name.to_owned());
                        ensure!(out.labels.insert(key, out.lines.len()).is_none(), "duplicate scenario label {name}");
                        out.global.entry(name.to_owned()).or_default().push(out.lines.len());
                    }
                    out.lines.push(line);
                }
            } else {
                if grid.name.ends_with(":Param") {
                    for row in grid.rows.iter().skip(1) {
                        if let Some(key) = row.first() {
                            let value = row.get(2).map_or("", String::as_str);
                            out.defaults.insert(
                                key.clone(),
                                if row.get(1).is_some_and(|s| s == "String") {
                                    Scalar::Text(value.into())
                                } else {
                                    Scalar::Number(value.parse().with_context(|| format!("invalid default parameter {key}"))?)
                                },
                            );
                        }
                    }
                }
                out.settings.push(grid);
            }
        }
        ensure!(out.lines.len() <= 100_000, "scenario book exceeds limit");
        Ok(out)
    }
    pub fn resolve(&self, grid: &str, label: &str) -> Result<usize> {
        let label = label.trim().trim_start_matches('*');
        if let Some(i) = self.labels.get(&(grid.into(), label.into())) {
            return Ok(*i);
        }
        let entries = self.global.get(label).with_context(|| format!("scenario label {label} not found"))?;
        ensure!(entries.len() == 1, "ambiguous cross-sheet label {label}");
        Ok(entries[0])
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn labels_are_scoped_and_ambiguous_cross_sheet_is_rejected() {
        let g = |name: &str| Grid { name: name.into(), rows: vec![vec!["Command".into()], vec!["*end".into()], vec!["EndScenario".into()]] };
        let book = Book::from_grids(vec![g("a"), g("b")]).unwrap();
        assert!(book.resolve("a", "*end").is_ok());
        assert!(book.resolve("other", "*end").is_err());
    }
}
