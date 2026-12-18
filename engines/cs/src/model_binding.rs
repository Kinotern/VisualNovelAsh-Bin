//! PFL model selection and DIF/INC parameter definitions.
//!
//! Slot interpretation belongs to the caller: this module accepts explicit
//! `(difference id, token)` selections and never assigns meanings to columns.
use anyhow::{Context, Result, bail, ensure};
use std::collections::{BTreeMap, BTreeSet};

/// The native CNF registry maps pose keys to explicit PFL paths; suffixes are
/// never synthesized from a pose name.
#[derive(Clone, Debug, Default)]
pub struct Registry {
    pub profiles: BTreeMap<String, String>,
    pub profile_path: String,
    pub data_ext: String,
    pub body: Option<String>,
}
impl Registry {
    pub fn parse(source: &str) -> Result<Self> {
        ensure!(source.len() <= 8 << 20, "CNF exceeds 8 MiB");
        let mut out = Self::default();
        let mut section = "";
        for raw in source.lines() {
            let line = clean(raw);
            if line.starts_with('#') {
                section = line;
                continue;
            }
            let fields: Vec<_> = line.split_whitespace().collect();
            if fields.is_empty() {
                continue;
            }
            match section {
                "#profile" => {
                    ensure!(fields.len() == 2, "malformed CNF profile: {line}");
                    out.profiles.insert(fields[0].to_lowercase(), fields[1].replace('\\', "/").to_lowercase());
                }
                "#profilepath" => out.profile_path = fields[0].to_lowercase(),
                "#dataext" => out.data_ext = fields[0].trim_start_matches('.').to_lowercase(),
                "#body" => out.body = Some(fields[0].into()),
                _ => {}
            }
        }
        Ok(out)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Character {
    pub group: String,
    pub model: String,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Motion {
    pub label: String,
    pub difference: String,
}
#[derive(Clone, Debug, Default)]
pub struct Profile {
    pub characters: BTreeMap<String, Character>,
    pub motions: BTreeMap<(String, String), Motion>,
}
impl Profile {
    pub fn parse(source: &str) -> Result<Self> {
        ensure!(source.len() <= 8 << 20, "PFL exceeds 8 MiB");
        let mut out = Self::default();
        let mut section = "";
        for raw in source.lines() {
            let line = clean(raw);
            if line.starts_with('#') {
                section = line;
                continue;
            }
            let fields: Vec<_> = line.split_whitespace().collect();
            match section {
                "#charaname" if !fields.is_empty() => {
                    ensure!(fields.len() == 3, "malformed PFL charaname: {line}");
                    out.characters.insert(fields[0].into(), Character { group: fields[1].into(), model: fields[2].into() });
                }
                "#motname" if !fields.is_empty() => {
                    ensure!(fields.len() == 4, "malformed PFL motname: {line}");
                    out.motions.insert((fields[0].into(), fields[1].into()), Motion { label: fields[2].into(), difference: fields[3].into() });
                }
                _ => {}
            }
        }
        Ok(out)
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Pattern {
    pub label: String,
    pub values: BTreeMap<String, f64>,
}
#[derive(Clone, Debug, Default)]
pub struct Difference {
    pub includes: Vec<String>,
    pub defaults: BTreeMap<String, f64>,
    pub categories: BTreeMap<u32, String>,
    pub patterns: BTreeMap<(u32, String), Pattern>,
}
fn clean(raw: &str) -> &str {
    raw.split("//").next().unwrap_or_default().trim()
}
impl Difference {
    pub fn parse(source: &str) -> Result<Self> {
        ensure!(source.len() <= 8 << 20, "DIF/INC exceeds 8 MiB");
        let mut out = Self::default();
        let mut section = "";
        let mut current = None;
        for raw in source.lines() {
            let line = clean(raw);
            if line.is_empty() {
                continue;
            }
            if line.starts_with('#') {
                section = line;
                current = None;
                continue;
            }
            let mut fields = line.split_whitespace();
            match section {
                "#include" => {
                    ensure!(fields.clone().count() == 1, "malformed DIF include: {line}");
                    ensure!(out.includes.len() < 4096, "too many DIF includes");
                    out.includes.push(line.into());
                }
                "#dif" => {
                    let id = fields.next().context("missing difference id")?.parse::<u32>().context("invalid difference id")?;
                    out.categories.insert(id, fields.collect::<Vec<_>>().join(" "));
                }
                "#pattern" if line.starts_with('%') => {
                    let mut fields = line[1..].split_whitespace();
                    let id = fields.next().context("missing pattern id")?.parse::<u32>().context("invalid pattern id")?;
                    let token = fields.next().context("missing pattern token")?;
                    let key = (id, token.to_owned());
                    ensure!(out.patterns.len() < 100_000, "too many DIF patterns");
                    out.patterns.insert(key.clone(), Pattern { label: fields.collect::<Vec<_>>().join(" "), values: BTreeMap::new() });
                    current = Some(key);
                }
                "#pattern" | "#defval" => {
                    let name = fields.next().context("missing variable")?;
                    let value = fields.next().context("missing variable value")?.parse::<f64>().context("invalid variable value")?;
                    ensure!(value.is_finite(), "non-finite variable {name}");
                    if section == "#defval" {
                        out.defaults.insert(name.into(), value);
                    } else if let Some(key) = &current {
                        out.patterns.get_mut(key).unwrap().values.insert(name.into(), value);
                    } else {
                        bail!("DIF variable before %pattern: {line}");
                    }
                }
                _ => {}
            }
        }
        Ok(out)
    }
    /// Read includes first, then overlay this file. Names are resolved by the
    /// caller's effective resource view, so patch and loose precedence is shared.
    pub fn load(name: &str, mut read: impl FnMut(&str) -> Result<String>) -> Result<Self> {
        fn visit(
            name: &str, depth: usize, active: &mut BTreeSet<String>, count: &mut usize, read: &mut impl FnMut(&str) -> Result<String>,
        ) -> Result<Difference> {
            ensure!(depth <= 32, "DIF include depth exceeds 32");
            *count += 1;
            ensure!(*count <= 4096, "DIF include traversal exceeds 4096 resources");
            let identity = name.replace('\\', "/").to_lowercase();
            ensure!(active.insert(identity.clone()), "DIF include cycle at {name}");
            let local = Difference::parse(&read(name).with_context(|| format!("read DIF/INC {name}"))?)?;
            let mut out = Difference::default();
            for include in &local.includes {
                let child = visit(include, depth + 1, active, count, read)?;
                out.defaults.extend(child.defaults);
                out.categories.extend(child.categories);
                out.patterns.extend(child.patterns);
            }
            out.defaults.extend(local.defaults);
            out.categories.extend(local.categories);
            out.patterns.extend(local.patterns);
            out.includes = local.includes;
            active.remove(&identity);
            Ok(out)
        }
        visit(name, 0, &mut BTreeSet::new(), &mut 0, &mut read)
    }
    /// Apply the final token for each difference id, in caller supplied order. Unknown
    /// ids/tokens are retained for diagnosis, since legacy image slots can coexist.
    pub fn select<'a>(&self, selections: impl IntoIterator<Item = (u32, &'a str)>) -> Selection {
        let mut out = Selection { values: self.defaults.clone(), ..Selection::default() };
        let mut latest = BTreeMap::new();
        for (ordinal, (id, token)) in selections.into_iter().enumerate() {
            latest.insert(id, (ordinal, token));
        }
        let mut picks: Vec<_> = latest.into_iter().map(|(id, (ordinal, token))| (ordinal, id, token)).collect();
        picks.sort_by_key(|p| p.0);
        for (_, id, token) in picks {
            if let Some(pattern) = self.patterns.get(&(id, token.to_owned())) {
                out.values.extend(pattern.values.clone());
                out.applied.push((id, token.into(), pattern.label.clone()));
            } else {
                out.unmapped.push((id, token.into()));
            }
        }
        out
    }
}
#[derive(Clone, Debug, Default)]
pub struct Selection {
    pub values: BTreeMap<String, f64>,
    pub applied: Vec<(u32, String, String)>,
    pub unmapped: Vec<(u32, String)>,
}
#[derive(Clone, Debug)]
pub struct Binding {
    pub character: Character,
    pub motion: Motion,
    pub selection: Selection,
}
impl Profile {
    pub fn bind<'a>(
        &self, choice: &str, motion: &str, selections: impl IntoIterator<Item = (u32, &'a str)>, read: impl FnMut(&str) -> Result<String>,
    ) -> Result<Binding> {
        let character = self.characters.get(choice).with_context(|| format!("PFL has no character choice {choice}"))?.clone();
        let motion = self.motions.get(&(choice.into(), motion.into())).with_context(|| format!("PFL has no motion {choice}/{motion}"))?.clone();
        let definition = Difference::load(&motion.difference, read)?;
        Ok(Binding { character, motion, selection: definition.select(selections) })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn cnf_uses_registered_profile_without_suffix_guessing() {
        let registry =
            Registry::parse("#profilepath\nm2config\n#dataext\npsz\n#body\nbody.dif\n#profile\nStYuuh01a styuuh01am.pfl // native registry\n").unwrap();
        assert_eq!(registry.profiles["styuuh01a"], "styuuh01am.pfl");
        assert!(!registry.profiles.contains_key("styuuh01am"));
        assert_eq!(registry.profile_path, "m2config");
        assert_eq!(registry.body.as_deref(), Some("body.dif"));
        assert!(Registry::parse("#profile\nmissing_path\n").is_err());
    }
    #[test]
    fn profile_selects_one_model_and_only_chosen_patterns() {
        let profile = Profile::parse("#charaname\nf body styuuh01fal\na body styuuh01aal\n#motname\nf 0 待機 test.dif\n").unwrap();
        let bound = profile.bind("f", "0", [(1, "b"), (9, "e")], |name| Ok(match name {
            "test.dif" => "#include\nbase.inc\n#defval\nface_mouth 99\n",
            "base.inc" => "#defval\nfade_v 1\n#dif\n1 髪型\n9 表情\n#pattern\n%1 a 下ろし\nfade_w 0\n%1 b ポニー\nfade_w 1\n%9 e 笑顔\nface_mouth 30\n%9 z 未選択\nface_mouth 55\n",
            _ => bail!("unexpected resource"),
        }.into())).unwrap();
        assert_eq!(bound.character.model, "styuuh01fal");
        assert_eq!(bound.selection.values["fade_w"], 1.0);
        assert_eq!(bound.selection.values["fade_v"], 1.0);
        assert_eq!(bound.selection.values["face_mouth"], 30.0);
        assert_eq!(bound.selection.applied.len(), 2);
    }
    #[test]
    fn include_cycles_and_nonfinite_values_fail() {
        assert!(Difference::load("a", |_| Ok("#include\na\n".into())).is_err());
        assert!(Difference::parse("#defval\nx NaN\n").is_err());
    }
    #[test]
    fn caller_order_controls_overlapping_variables_and_unknowns_are_visible() {
        let dif = Difference::parse("#pattern\n%2 1 頬\nface_cheek 0\n%5 i 表情\nface_cheek 4\n").unwrap();
        let selected = dif.select([(2, "1"), (5, "i"), (8, "x")]);
        assert_eq!(selected.values["face_cheek"], 4.0);
        assert_eq!(selected.unmapped, [(8, "x".into())]);
    }
    #[test]
    fn repeated_difference_uses_final_token_without_old_variables() {
        let dif = Difference::parse("#pattern\n%1 a first\nold_only 1\nx 1\n%1 b second\nx 2\n").unwrap();
        let selected = dif.select([(1, "a"), (1, "b")]);
        assert_eq!(selected.applied.len(), 1);
        assert!(!selected.values.contains_key("old_only"));
        assert_eq!(selected.values["x"], 2.0);
    }
    #[test]
    fn missing_include_and_unknown_profile_choices_are_errors() {
        assert!(Difference::load("a", |name| { if name == "a" { Ok("#include\nmissing.inc\n".into()) } else { bail!("missing {name}") } }).is_err());
        let profile = Profile::parse("#charaname\na body actual_model\n#motname\na 0 待機 a.dif\n").unwrap();
        assert!(profile.bind("missing", "0", [], |_| Ok(String::new())).is_err());
        assert!(profile.bind("a", "missing", [], |_| Ok(String::new())).is_err());
    }
}
