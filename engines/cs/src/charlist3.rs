//! CatSystem2 CHTABLE3 的 `config.int/CharList.cl` 文本索引。
//!
//! This preserves the observed graph and does not treat rows as named outfit presets.

use crate::text::{self, Codepage};
use anyhow::{Context, Result, ensure};
use std::collections::{BTreeMap, HashSet};

const MAX_BYTES: usize = 8 << 20;
const MAX_SECTIONS: usize = 4096;
const MAX_ROWS: usize = 100_000;
const MAX_CELLS: usize = 1_000_000;
const MAX_DEPTH: usize = 64;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Row {
    /// Observed slot tokens are preserved verbatim; model parameter bindings are not inferred.
    pub picks: Vec<String>,
    /// Optional next resource in the observed pose → wear → under → cheek → face → accessory graph.
    pub next: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Section {
    pub resource: String,
    pub rows: Vec<Row>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CharList {
    /// `_TOP_` rows point to initial pose sections.
    pub roots: Vec<String>,
    /// File order is preserved because row ordinal is meaningful to callers.
    pub sections: Vec<Section>,
    index: BTreeMap<String, usize>,
}

impl CharList {
    pub fn parse(bytes: &[u8], cp: Codepage) -> Result<Self> {
        ensure!(bytes.len() <= MAX_BYTES, "CharList.cl exceeds 8 MiB");
        ensure!(vnab_core::encoding::clean(bytes, cp), "CharList.cl is not valid in the selected codepage");
        Self::parse_text(&text::decode(bytes, cp))
    }

    pub fn parse_text(source: &str) -> Result<Self> {
        ensure!(source.len() <= MAX_BYTES, "CharList.cl exceeds 8 MiB");
        let mut list = Self::default();
        let mut current: Option<String> = None;
        let mut body: Vec<(usize, String)> = Vec::new();
        let mut total_rows = 0usize;
        let mut total_cells = 0usize;
        let flush = |name: String, body: &mut Vec<(usize, String)>, list: &mut Self, total_rows: &mut usize, total_cells: &mut usize| -> Result<()> {
            if name == "_TOP_" {
                for (line_no, line) in body.drain(..) {
                    let line = line.trim();
                    if line.is_empty() {
                        continue;
                    }
                    let (pick, next) = line.split_once(char::is_whitespace).context(format!("CharList.cl line {line_no}: malformed TOP row"))?;
                    ensure!(pick == "@", "CharList.cl line {line_no}: TOP marker must be @");
                    let target = next.trim();
                    ensure!(!target.is_empty() && !target.contains(char::is_whitespace), "CharList.cl line {line_no}: malformed root resource");
                    list.roots.push(target.to_owned());
                    *total_rows += 1;
                }
            } else {
                ensure!(list.sections.len() < MAX_SECTIONS, "CharList.cl exceeds 4096 sections");
                ensure!(!list.index.contains_key(&name), "duplicate CharList.cl section {name}");
                let mut rows = Vec::new();
                for (line_no, raw) in body.drain(..) {
                    let line = raw.trim();
                    if line.is_empty() {
                        continue;
                    }
                    let (csv, next) = match line.split_once(char::is_whitespace) {
                        Some((a, b)) if !b.trim().is_empty() => (a.trim_end(), Some(b.trim().to_owned())),
                        _ => (line, None),
                    };
                    if let Some(ref target) = next {
                        ensure!(!target.contains(char::is_whitespace), "CharList.cl line {line_no}: malformed next resource");
                    }
                    // Check before allocating the per-cell String vector.
                    let cells = csv.bytes().filter(|&b| b == b',').count() + 1;
                    *total_cells = total_cells.checked_add(cells).context("CharList.cl cell count overflow")?;
                    ensure!(*total_cells <= MAX_CELLS, "CharList.cl exceeds 1000000 cells");
                    let picks: Vec<String> = csv
                        .split(',')
                        .map(|v| {
                            let token = v.trim();
                            ensure!(token.len() <= 4096 && !token.chars().any(char::is_control), "CharList.cl line {line_no}: invalid cell");
                            Ok(token.to_owned())
                        })
                        .collect::<Result<_>>()?;
                    ensure!(!picks.is_empty(), "CharList.cl line {line_no}: empty pick vector");
                    rows.push(Row { picks, next });
                    *total_rows += 1;
                    ensure!(*total_rows <= MAX_ROWS, "CharList.cl exceeds 100000 rows");
                }
                let ix = list.sections.len();
                list.index.insert(name.clone(), ix);
                list.sections.push(Section { resource: name, rows });
            }
            body.clear();
            ensure!(*total_rows <= MAX_ROWS, "CharList.cl exceeds 100000 rows");
            Ok(())
        };

        for (idx, raw) in source.lines().enumerate() {
            let line_no = idx + 1;
            let line = raw.trim_end_matches('\r');
            if let Some(header) = line.strip_prefix('#') {
                if let Some(name) = current.take() {
                    flush(name, &mut body, &mut list, &mut total_rows, &mut total_cells)?;
                }
                ensure!(!header.trim().is_empty(), "CharList.cl line {line_no}: empty section name");
                current = Some(header.trim().to_owned());
            } else if line.trim().is_empty() || line.trim_start().starts_with(';') {
                continue;
            } else {
                ensure!(current.is_some(), "CharList.cl line {line_no}: data before first section");
                body.push((line_no, line.to_owned()));
            }
        }
        if let Some(name) = current {
            flush(name, &mut body, &mut list, &mut total_rows, &mut total_cells)?;
        }
        ensure!(!list.roots.is_empty(), "CharList.cl has no TOP roots");

        let mut graph = BTreeMap::<String, Vec<String>>::new();
        for s in &list.sections {
            graph.insert(s.resource.clone(), s.rows.iter().filter_map(|r| r.next.clone()).collect());
        }
        for root in &list.roots {
            ensure!(list.index.contains_key(root), "CharList.cl TOP refers to missing section {root}");
        }
        for (from, targets) in &graph {
            for target in targets {
                ensure!(list.index.contains_key(target), "CharList.cl section {from} refers to missing section {target}");
            }
        }
        fn visit(
            node: &str, depth: usize, graph: &BTreeMap<String, Vec<String>>, active: &mut HashSet<String>, done: &mut BTreeMap<String, usize>,
        ) -> Result<usize> {
            ensure!(depth <= MAX_DEPTH, "CharList.cl graph exceeds 64 levels at {node}");
            if let Some(&height) = done.get(node) {
                ensure!(depth + height <= MAX_DEPTH, "CharList.cl graph exceeds 64 levels at {node}");
                return Ok(height);
            }
            ensure!(active.insert(node.to_owned()), "cycle in CharList.cl at {node}");
            let mut height = 0;
            if let Some(next) = graph.get(node) {
                for target in next {
                    height = height.max(1 + visit(target, depth + 1, graph, active, done)?);
                }
            }
            active.remove(node);
            done.insert(node.to_owned(), height);
            Ok(height)
        }
        let mut active = HashSet::new();
        let mut done = BTreeMap::new();
        // Visit every section, including sections unreachable from TOP.
        for section in &list.sections {
            visit(&section.resource, 0, &graph, &mut active, &mut done)?;
        }
        Ok(list)
    }

    /// Resolve one complete path through the table, using zero-based root and row ordinals.
    ///
    /// Later rows replace individual slots; an exact `@` inherits the previous slot.
    /// Empty strings and multi-character values are ordinary replacements. The native
    /// consumer then replaces every remaining `@` character with `0` in its output.
    /// No Cartesian product of the table is allocated.
    pub fn select(&self, root: usize, rows: &[usize]) -> Result<Vec<String>> {
        ensure!(rows.len() <= MAX_DEPTH + 1, "CharList.cl selection exceeds 64 levels");
        let mut resource = self.roots.get(root).context("CharList.cl root index out of range")?.as_str();
        let mut tokens: Vec<String> = Vec::new();
        let mut active = HashSet::new();
        for (depth, &ordinal) in rows.iter().enumerate() {
            ensure!(active.insert(resource), "cycle in CharList.cl selection at {resource}");
            let section = self.section(resource).context(format!("CharList.cl selection refers to missing section {resource}"))?;
            let row = section.rows.get(ordinal).context(format!("CharList.cl row index {ordinal} out of range in {resource}"))?;
            for (slot, value) in row.picks.iter().enumerate() {
                if slot >= tokens.len() {
                    tokens.push(value.clone());
                } else if value != "@" {
                    tokens[slot] = value.clone();
                }
            }
            match row.next.as_deref() {
                Some(next) => resource = next,
                None => {
                    ensure!(depth + 1 == rows.len(), "CharList.cl selection has rows after its terminal section");
                    return Ok(tokens.into_iter().map(|value| value.replace('@', "0")).collect());
                }
            }
        }
        anyhow::bail!("CharList.cl selection is missing a row for {resource}")
    }

    /// Return the native comma-separated resource specification for a complete selection.
    #[cfg(test)]
    pub fn select_string(&self, root: usize, rows: &[usize]) -> Result<String> {
        Ok(self.select(root, rows)?.join(","))
    }
    pub fn section(&self, resource: &str) -> Option<&Section> {
        self.index.get(resource).and_then(|&i| self.sections.get(i))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const VALID: &str = "#_TOP_\n@ pose.txt\n#pose.txt\n@ wear.txt\n#wear.txt\n@,0,a\n";

    #[test]
    fn selection_merges_slots_and_preserves_empty_and_long_values() {
        let source = "#_TOP_\n@ pose\n#pose\nStYuuh01al,f,a,old,tail,@ wear\n#wear\n@,@,b,,@,@,image.hg3 face\n#face\n@,@,@,@,@,@,@,x@y\n";
        let table = CharList::parse_text(source).unwrap();
        assert_eq!(table.select(0, &[0, 0, 0]).unwrap(), ["StYuuh01al", "f", "b", "", "tail", "0", "image.hg3", "x0y"]);
        assert_eq!(table.select_string(0, &[0, 0, 0]).unwrap(), "StYuuh01al,f,b,,tail,0,image.hg3,x0y");
        // A later narrow vector inherits the entire earlier tail.
        let narrow = CharList::parse_text("#_TOP_\n@ p\n#p\nmodel,a,42 q\n#q\n@,b\n").unwrap();
        assert_eq!(narrow.select(0, &[0, 0]).unwrap(), ["model", "b", "42"]);
    }

    #[test]
    fn selection_rejects_invalid_or_incomplete_paths() {
        let table = CharList::parse_text(VALID).unwrap();
        assert!(table.select(1, &[0, 0]).is_err());
        assert!(table.select(0, &[]).is_err());
        assert!(table.select(0, &[0]).is_err());
        assert!(table.select(0, &[1, 0]).is_err());
        assert!(table.select(0, &[0, 1]).is_err());
        assert!(table.select(0, &[0, 0, 0]).is_err());
        assert!(table.select(0, &vec![0; MAX_DEPTH + 2]).is_err());
        // Public graph fields may be edited after parsing; guard the traversal too.
        let mut missing = table.clone();
        missing.sections[0].rows[0].next = Some("missing".into());
        assert!(missing.select(0, &[0, 0]).is_err());
        let mut cyclic = table.clone();
        cyclic.sections[0].rows[0].next = Some("pose.txt".into());
        assert!(cyclic.select(0, &[0, 0]).is_err());
    }
    #[test]
    fn variable_width_vectors_and_chain() {
        let table = CharList::parse_text(VALID).unwrap();
        assert_eq!(table.roots, ["pose.txt"]);
        assert_eq!(table.section("pose.txt").unwrap().rows[0].next.as_deref(), Some("wear.txt"));
        assert_eq!(table.section("wear.txt").unwrap().rows[0].picks, ["@", "0", "a"]);
        let empty = CharList::parse_text("#_TOP_\n@ p\n#p\n@,,a\n").unwrap();
        assert_eq!(empty.section("p").unwrap().rows[0].picks, ["@", "", "a"]);
        let variable = CharList::parse_text("#_TOP_\n@ p\n#p\n@\n@,0,a,9\n").unwrap();
        assert_eq!(variable.section("p").unwrap().rows.iter().map(|r| r.picks.len()).collect::<Vec<_>>(), [1, 4]);
    }

    #[test]
    fn rejects_missing_reference_and_cycle_even_when_unreachable() {
        assert!(CharList::parse_text("#_TOP_\n@ absent\n").is_err());
        assert!(CharList::parse_text("#_TOP_\n@ p\n#p\n@,x absent\n").is_err());
        assert!(CharList::parse_text("#_TOP_\n@ p\n#p\n@ q\n#q\n@ p\n").is_err());
        assert!(CharList::parse_text("#_TOP_\n@ p\n#p\n@\n#orphan\n@ orphan\n").is_err());
    }

    #[test]
    fn enforces_bounds_and_strict_cp932() {
        let too_large = vec![b' '; MAX_BYTES + 1];
        assert!(CharList::parse(&too_large, Codepage::Cp932).is_err());
        assert!(CharList::parse(&[0x81], Codepage::Cp932).is_err());
    }
    #[test]
    fn rejects_excessive_cells_before_allocating_the_row() {
        let source = format!("#_TOP_\n@ p\n#p\n{}\n", ",".repeat(MAX_CELLS));
        let error = CharList::parse_text(&source).unwrap_err().to_string();
        assert!(error.contains("1000000 cells"), "{error}");
    }
    #[test]
    fn cached_descendants_cannot_bypass_depth_limit() {
        let mut source = String::from("#_TOP_\n@ p000\n");
        // Visit leaf-first: a cached child still contributes its full height.
        for i in (0..=65).rev() {
            source.push_str(&format!("#p{i:03}\n"));
            if i < 65 {
                source.push_str(&format!("@ p{:03}\n", i + 1));
            } else {
                source.push_str("@\n");
            }
        }
        let error = CharList::parse_text(&source).unwrap_err().to_string();
        assert!(error.contains("64 levels"), "{error}");
    }
}
