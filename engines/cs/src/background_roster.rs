//! Conservative background recovery when no BGTABLE is declared.
//! Intersect the authored tone roster with exact names used by scene/active
//! patch CSTs. A bg command alone also displays UI/CG and is not a classifier.
use crate::{
    merged::{Merged, Src},
    text::Codepage,
    vpath::Table,
};
use anyhow::{Context, Result, ensure};
use std::collections::{BTreeMap, BTreeSet};
use vnab_core::Task;

fn tone_names(source: &str) -> BTreeSet<String> {
    let mut in_tone = false;
    let mut names = BTreeSet::new();
    for raw in source.lines() {
        let line = raw.split("//").next().unwrap_or_default().trim();
        if line.starts_with('#') {
            in_tone = line.to_ascii_lowercase().starts_with("#tone") && line.contains('(') && line.ends_with(')');
        } else if in_tone && !line.is_empty() && line.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '/' | '\\' | '.' | '-')) {
            names.insert(line.replace('\\', "/").to_ascii_lowercase());
        }
    }
    names
}
fn displayed_names(records: &[crate::cst::Record], roster: &BTreeSet<String>) -> BTreeSet<String> {
    let mut names = BTreeSet::new();
    for record in records {
        let crate::cst::Record::Command(line) = record else { continue };
        let words: Vec<_> = crate::gallery::strip_condition(line).split_whitespace().collect();
        if words.len() < 3 || !words[0].eq_ignore_ascii_case("bg") {
            continue;
        }
        let name = words[2].split(',').next().unwrap_or_default().replace('\\', "/").to_ascii_lowercase();
        if roster.contains(&name) {
            names.insert(name);
        }
    }
    names
}
pub(crate) fn recover(merged: &Merged, table: &Table, cp: Codepage, task: &Task) -> Result<Option<Vec<String>>> {
    if !table.categories.iter().any(|c| c.name.eq_ignore_ascii_case("scene") && c.ext.eq_ignore_ascii_case("cst")) {
        return Ok(None);
    }
    let Some(roster_file) = merged.files.iter().find(|f| !f.extra && f.ns.eq_ignore_ascii_case("config") && f.name.eq_ignore_ascii_case("bgtone.tbl")) else {
        return Ok(None);
    };
    let bytes = roster_file.read()?;
    ensure!(bytes.len() <= 8 << 20, "background tone roster exceeds 8 MiB");
    let cp = if vnab_core::encoding::clean(&bytes, Codepage::Utf8) { Codepage::Utf8 } else { cp };
    let roster = tone_names(&crate::text::decode(&bytes, cp));
    if roster.is_empty() {
        return Ok(None);
    }
    let mut sources = BTreeMap::new();
    for file in merged.files.iter().filter(|f| !f.extra && f.ext() == "cst") {
        let patch = matches!(&file.src, Src::Member(a, _) if merged.patch_archives.iter().any(|p| p.path == a.path));
        if file.ns.eq_ignore_ascii_case("scene") || patch {
            sources.entry(file.source()).or_insert(file);
        }
    }
    let mut found = BTreeSet::new();
    for file in sources.into_values() {
        task.check()?;
        let bytes = file.read()?;
        let scene = crate::cst::Scene::parse_read(&bytes, crate::text::Read::Auto(None))
            .or_else(|_| crate::cst::Scene::parse_with(&bytes, cp))
            .with_context(|| file.source())?;
        found.extend(displayed_names(&scene.records, &roster));
    }
    if found.is_empty() {
        return Ok(None);
    }
    Ok(Some(found.into_iter().collect()))
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn roster_is_explicit_and_bg_arguments_are_exact() {
        let roster = tone_names("not_in_section\n#tone1(100,100,100) // normal\nroom_day\nroom_night\n#other\nnot_in_tone\n");
        assert_eq!(roster.iter().map(String::as_str).collect::<Vec<_>>(), ["room_day", "room_night"]);
        let records = vec![
            crate::cst::Record::Command("bg 0 room_day".into()),
            crate::cst::Record::Command("bg 0 button".into()),
            crate::cst::Record::Command("bg 1 #700".into()),
            crate::cst::Record::Command("bgm room_night".into()),
        ];
        assert_eq!(displayed_names(&records, &roster).into_iter().collect::<Vec<_>>(), ["room_day"]);
    }
}
