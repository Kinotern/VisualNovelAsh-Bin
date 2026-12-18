//! Lazy CHTABLE3 gallery choices. Only the selected path is materialized.
use crate::{
    charlist3::CharList,
    merged::{File, Merged, Src},
    model_binding::{Difference, Profile, Registry},
    text::Codepage,
    vpath::Table,
};
use anyhow::{Context, Result, bail, ensure};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use vnab_core::{
    Task,
    engine::{Facet, GalleryGroup, GalleryItem, Shelf},
};

#[derive(Default)]
pub struct Backend {
    registry: Registry,
    images: crate::mixed_selector::ImageCatalog,
    lists: Vec<CharList>,
    items: Vec<Item>,
    files: Vec<File>,
    patches: Vec<String>,
    profiles: BTreeMap<String, Profile>,
    texts: BTreeMap<String, String>,
    definitions: BTreeMap<String, Difference>,
}
struct Item {
    list: usize,
    root: usize,
    pose: usize,
    label: String,
}
#[derive(Debug)]
pub(crate) struct MissingModel(pub String);
impl std::fmt::Display for MissingModel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "missing CHTABLE3 model {}", self.0)
    }
}
impl std::error::Error for MissingModel {}
pub struct Selected {
    pub file: File,
    pub values: BTreeMap<String, f64>,
    pub motion_label: String,
    pub group: String,
    pub layers: Option<Vec<String>>,
    pub skipped_layers: Vec<String>,
}
impl Selected {
    /// Prefer a named timeline; older profiles can name the exact root motion
    /// instead. The PFL component group is not necessarily a PSB object name.
    pub fn play(&self, model: &vnab_psb::emote::Model) -> Result<vnab_psb::emote::Play> {
        use vnab_psb::emote::Play;
        let timelines: Vec<_> = model.plays().into_iter().filter(|(label, play)| label == &self.motion_label && matches!(play, Play::Timeline(_))).collect();
        if timelines.len() == 1 {
            return Ok(timelines[0].1.clone());
        }
        ensure!(timelines.is_empty(), "ambiguous named timeline {}", self.motion_label);
        let motions: Vec<_> = model
            .objects
            .iter()
            .filter_map(|(group, motions)| motions.contains_key(&self.motion_label).then(|| Play::Motion(group.clone(), self.motion_label.clone())))
            .collect();
        let requested = if motions.len() == 1 {
            Some(motions[0].clone())
        } else {
            motions.iter().find(|p| matches!(p, Play::Motion(group, _) if group == &self.group)).cloned()
        };
        if let Some(requested) = requested {
            if let (Some((base_group, base_name)), Play::Motion(wanted_group, wanted_name)) = (&model.base, &requested) {
                // Legacy PFL selects a body component inside the declared root.
                // Draw its verified parent structure; the component alone can
                // contain only deformers and therefore has no raster geometry.
                let mut pending = vec![(base_group.clone(), base_name.clone())];
                let mut seen = BTreeSet::new();
                while let Some((group, name)) = pending.pop() {
                    if !seen.insert((group.clone(), name.clone())) {
                        continue;
                    }
                    ensure!(seen.len() <= 100_000, "motion dependency graph too large");
                    if &group == wanted_group && &name == wanted_name {
                        return Ok(Play::Motion(base_group.clone(), base_name.clone()));
                    }
                    if let Some(motion) = model.objects.get(&group).and_then(|m| m.get(&name)) {
                        pending.extend(motion.layers.iter().flat_map(|l| &l.frames).filter_map(|frame| match &frame.source {
                            vnab_psb::emote::Source::Motion(c, m) => Some((c.clone(), m.clone())),
                            _ => None,
                        }));
                    }
                }
                bail!("profile action {} is not part of the declared model root", self.motion_label);
            }
            return Ok(requested);
        }
        bail!(
            "model action {} not uniquely found; base={:?}, objects={:?}",
            self.motion_label,
            model.base,
            model.objects.iter().map(|(g, m)| (g, m.keys().collect::<Vec<_>>())).collect::<Vec<_>>()
        )
    }
}
impl Backend {
    pub fn load(root: &Path, merged: &Merged, table: &Table, task: &Task) -> Result<Self> {
        let mut paths = BTreeSet::new();
        for file in merged.files.iter().filter(|f| !f.extra && f.ext() == "fes") {
            task.check()?;
            let bytes = file.read()?;
            // Older FES bodies can contain noncanonical MBCS bytes; retain the
            // lossless CP932 fallback used by the existing gallery scanner.
            let source = if crate::fes::is_fes(&bytes) {
                crate::fes::Fes::parse_read(&bytes, crate::text::Read::Auto(None))
                    .or_else(|_| crate::fes::Fes::parse_with(&bytes, Codepage::Cp932))
                    .with_context(|| file.source())?
                    .text
            } else {
                // Real loose FES overrides can be directive source (e.g. SS
                // fes/choice.fes). Their extension does not imply a binary header.
                let source = decode_config(&bytes);
                if !source.lines().any(|line| line.trim() == "#DEFINE") {
                    continue;
                }
                source
            };
            paths.extend(chtable_paths(&source));
        }
        let mut out = Self::default();
        if paths.is_empty() {
            return Ok(out);
        }
        out.files = merged.files.clone();
        out.patches = merged.patches.clone();
        out.images =
            crate::mixed_selector::ImageCatalog::new(merged.files.iter().filter(|f| f.patch || f.ns.eq_ignore_ascii_case("image")).map(|f| f.name.as_str()));
        if let Some(file) = out.config_file("m2view.cnf") {
            out.registry = Registry::parse(&decode_config(&file.read()?))?;
        }
        // Decode only small configuration files; PSZ payloads remain unread.
        let config_namespace = out.config_namespace();
        for file in merged
            .files
            .iter()
            .filter(|f| (f.ns.eq_ignore_ascii_case(&config_namespace) && !f.extra || f.patch) && matches!(f.ext().as_str(), "pfl" | "dif" | "inc"))
        {
            task.check()?;
            let key = file.name.replace('\\', "/").to_lowercase();
            // Use the same winning member for profiles and their dependencies.
            if out.config_file(&file.name).is_some_and(|winner| winner.source() == file.source()) {
                let text = decode_config(&file.read()?);
                out.texts.insert(key, text);
            }
        }
        // Only registered profiles are runtime inputs. Unregistered SDK examples
        // can use a different grammar and must not block the game's gallery.
        for name in out.registry.profiles.values().collect::<BTreeSet<_>>() {
            let text = out.texts.get(name).with_context(|| format!("missing registered profile {name}"))?;
            out.profiles.insert(name.clone(), Profile::parse(text).with_context(|| name.clone())?);
        }
        let mut definitions: BTreeSet<String> = out.profiles.values().flat_map(|p| p.motions.values().map(|m| m.difference.clone())).collect();
        definitions.extend(out.registry.body.iter().cloned());
        for name in definitions {
            let definition = Difference::load(&name, |name| {
                out.texts.get(&name.replace('\\', "/").to_lowercase()).cloned().with_context(|| format!("missing model dependency {name}"))
            })?;
            out.definitions.insert(name.replace('\\', "/").to_lowercase(), definition);
        }
        for path in paths {
            let bytes = crate::tables::TablePaths::read_from_merged(merged, root, table, &path)?;
            let list = CharList::parse(&bytes, config_codepage(&bytes))?;
            let li = out.lists.len();
            for (ri, resource) in list.roots.iter().enumerate() {
                let section = list.section(resource).context("missing CHTABLE3 root")?;
                for (pi, pose) in section.rows.iter().enumerate() {
                    let label = pose.picks.first().cloned().unwrap_or_default();
                    out.items.push(Item { list: li, root: ri, pose: pi, label });
                }
            }
            out.lists.push(list);
        }
        Ok(out)
    }
    fn item(&self, item: &str) -> Option<&Item> {
        self.items.get(item.strip_prefix('t')?.parse::<usize>().ok()?)
    }
    fn resource_file(&self, category: &str, name: &str) -> Option<&File> {
        let same = |f: &&File| f.name.replace('\\', "/").eq_ignore_ascii_case(&name.replace('\\', "/"));
        self.files.iter().filter(same).find(|f| !f.extra && f.ns.eq_ignore_ascii_case(category)).or_else(|| {
            self.files.iter().filter(same).filter(|f| f.patch).min_by_key(|f| {
                let archive = match &f.src {
                    Src::Member(a, _) => a.name(),
                    _ => String::new(),
                };
                self.patches.iter().position(|p| p.eq_ignore_ascii_case(&archive)).unwrap_or(usize::MAX)
            })
        })
    }
    fn config_namespace(&self) -> String {
        if self.registry.profile_path.is_empty() { "m2config".into() } else { self.registry.profile_path.clone() }
    }
    fn config_file(&self, name: &str) -> Option<&File> {
        self.resource_file(&self.config_namespace(), name)
    }
    fn definition(&self, name: &str) -> Result<&Difference> {
        self.definitions.get(&name.replace('\\', "/").to_lowercase()).with_context(|| format!("missing model definition {name}"))
    }
    #[cfg(test)]
    fn profile(&self, item: &Item) -> Option<&Profile> {
        self.registry.profiles.get(&item.label.to_lowercase()).and_then(|name| self.profiles.get(name))
    }
    pub fn index(&self) -> Vec<GalleryGroup> {
        let mut groups: Vec<GalleryGroup> = Vec::new();
        for (i, item) in self.items.iter().enumerate() {
            let root = &self.lists[item.list].roots[item.root];
            let name = root.split_once('@').map_or(root.as_str(), |(_, tail)| tail).trim_end_matches(".txt").to_owned();
            let gi = groups.iter().position(|g| g.name == name).unwrap_or_else(|| {
                groups.push(GalleryGroup { name: name.clone(), shelf: Shelf::Sprite, items: Vec::new() });
                groups.len() - 1
            });
            let label = if item.label.eq_ignore_ascii_case("null") {
                self.walk(item, &BTreeMap::new(), false)
                    .and_then(|(rows, _)| self.lists[item.list].select(item.root, &rows))
                    .ok()
                    .and_then(|tokens| tokens.first().cloned())
                    .unwrap_or_else(|| format!("{} {}", name, item.pose + 1))
            } else {
                item.label.clone()
            };
            groups[gi].items.push(GalleryItem::new(format!("t{i}"), label, Some(1)));
        }
        groups
    }
    fn facet_key(depth: usize, resource: &str) -> String {
        format!("stage{depth}:{resource}")
    }
    fn walk(&self, item: &Item, picks: &BTreeMap<String, String>, strict: bool) -> Result<(Vec<usize>, Vec<String>)> {
        let list = &self.lists[item.list];
        let mut rows = vec![item.pose];
        let mut resources = Vec::new();
        let mut next = list.section(&list.roots[item.root]).context("missing pose section")?.rows.get(item.pose).context("missing pose")?.next.clone();
        while let Some(resource) = next {
            ensure!(resources.len() < 64, "CHTABLE3 selection exceeds 64 stages");
            let section = list.section(&resource).context("missing CHTABLE3 stage")?;
            let key = Self::facet_key(resources.len(), &resource);
            let wanted = picks.get(&key).map(|s| s.parse::<usize>());
            let row = match wanted {
                Some(Ok(n)) if n < section.rows.len() => n,
                None => 0,
                _ if !strict => 0,
                _ => bail!("CHTABLE3 row out of range in {resource}"),
            };
            next = section.rows.get(row).context("empty CHTABLE3 stage")?.next.clone();
            rows.push(row);
            resources.push(resource);
        }
        Ok((rows, resources))
    }
    fn token_profile(&self, tokens: &[String]) -> Option<&Profile> {
        let root = tokens.first()?;
        // Legacy HG tables may share names with installed M2 profiles. A CSV
        // backed by actual image layers uses native image slots, including slot0=0.
        if tokens.len() > 1 && self.images.has_layer_group(root) {
            return None;
        }
        self.registry.profiles.get(&root.to_lowercase()).and_then(|name| self.profiles.get(name))
    }
    fn row_label(&self, item: &Item, resource: &str, depth: usize, row: usize, saved: &BTreeMap<String, String>) -> String {
        let list = &self.lists[item.list];
        let picks = &list.section(resource).unwrap().rows[row].picks;
        let mut saved = saved.clone();
        saved.insert(Self::facet_key(depth, resource), row.to_string());
        let tokens = self.walk(item, &saved, false).and_then(|(rows, _)| list.select(item.root, &rows)).unwrap_or_default();
        let profile = self.token_profile(&tokens);
        let choice = tokens.get(1).map(String::as_str).unwrap_or_default();
        let definition = profile.and_then(|p| p.motions.get(&(choice.into(), "0".into()))).and_then(|m| self.definition(&m.difference).ok());
        let mut labels = Vec::new();
        if picks.get(1).is_some_and(|p| p != "@") && profile.and_then(|p| p.characters.get(choice)).is_some() {
            labels.push(trf!("服装 {}", "Outfit {}", choice));
        }
        if let Some(dif) = definition {
            for (i, token) in picks.iter().enumerate().skip(2).filter(|(_, t)| t.as_str() != "@") {
                if let Some(pattern) = dif.patterns.get(&((i - 1) as u32, token.clone())) {
                    let label =
                        if pattern.label.is_empty() { dif.categories.get(&((i - 1) as u32)).cloned().unwrap_or_default() } else { pattern.label.clone() };
                    if !label.is_empty() && !labels.contains(&label) {
                        labels.push(label);
                    }
                }
            }
        }
        if labels.is_empty() { trf!("选项 {}", "Choice {}", row + 1) } else { labels.join(" · ") }
    }
    pub fn facets(&self, item: &str) -> Vec<Facet> {
        self.facets_with(item, &BTreeMap::new())
    }
    pub fn facets_with(&self, item: &str, saved: &BTreeMap<String, String>) -> Vec<Facet> {
        let Some(item) = self.item(item) else { return Vec::new() };
        let list = &self.lists[item.list];
        let Ok((rows, resources)) = self.walk(item, saved, false) else { return Vec::new() };
        let mut out = Vec::new();
        for (depth, resource) in resources.iter().enumerate() {
            let section = list.section(resource).unwrap();
            let head = resource.split_once('@').map_or(resource.as_str(), |(head, _)| head);
            let title = match head.trim_end_matches(|c: char| c.is_ascii_digit()) {
                "wear" => tr!("服装", "Outfit"),
                "under" => tr!("身体差分", "Body variation"),
                "cheek" => tr!("面颊", "Cheeks"),
                "face" => tr!("表情", "Expression"),
                "accessory" => tr!("配饰", "Accessories"),
                _ => head,
            }
            .to_owned();
            let choices = section.rows.iter().enumerate().map(|(row, _)| (row.to_string(), self.row_label(item, resource, depth, row, saved))).collect();
            out.push((Self::facet_key(depth, resource), title, choices));
        }
        if let Ok(tokens) = list.select(item.root, &rows) {
            if let (Some(profile), Some(choice)) = (self.token_profile(&tokens), tokens.get(1)) {
                let motions = profile.motions.iter().filter(|((c, _), _)| c == choice).map(|((_, id), m)| (id.clone(), m.label.clone())).collect();
                out.push(("motion".into(), tr!("动作", "Motion").into(), motions));
            }
        }
        out
    }
    fn choices(&self, item: &Item, facets: &BTreeMap<String, String>) -> Result<(Vec<usize>, String)> {
        let (rows, _) = self.walk(item, facets, true)?;
        let tokens = self.lists[item.list].select(item.root, &rows)?;
        let motion = facets.get("motion").cloned().unwrap_or_else(|| "0".into());
        if let Some(profile) = self.token_profile(&tokens) {
            let choice = tokens.get(1).context("CHTABLE3 model has no outfit")?;
            ensure!(profile.motions.contains_key(&(choice.clone(), motion.clone())), "CHTABLE3 has no registered motion {choice}/{motion}");
        } else {
            ensure!(motion == "0", "static HG image has no motion {motion}");
        }
        Ok((rows, motion))
    }
    #[cfg(test)]
    pub(crate) fn motion_ids(&self, item: &str, rows: &[usize]) -> Result<Vec<String>> {
        let item = self.item(item).context("unknown selected pose")?;
        let tokens = self.lists[item.list].select(item.root, rows)?;
        Ok(match self.token_profile(&tokens) {
            Some(profile) => {
                let choice = tokens.get(1).context("missing outfit")?;
                let ids: Vec<_> = profile.motions.keys().filter(|(c, _)| c == choice).map(|(_, id)| id.clone()).collect();
                ensure!(!ids.is_empty(), "no declared motions for model outfit {choice}");
                ids
            }
            None => vec!["0".into()],
        })
    }
    pub fn variants_with(&self, item: &str, facets: &BTreeMap<String, String>) -> Vec<(String, String)> {
        let Some(entry) = self.item(item) else { return Vec::new() };
        let (rows, motion) = match self.choices(entry, facets) {
            Ok(choice) => choice,
            Err(error) => return vec![(format!("error:{error:#}"), tr!("无法载入选项", "Selection unavailable").into())],
        };
        let key = format!("{};{}", rows.iter().map(usize::to_string).collect::<Vec<_>>().join(","), motion);
        // Keep the full selected path as the variant identity; no global product.
        vec![(key, format!("{} · {}", entry.label, rows.iter().skip(1).map(|n| (n + 1).to_string()).collect::<Vec<_>>().join(" / ")))]
    }
    pub fn selected(&self, item: &str, variant: &str) -> Result<Selected> {
        let item = self.item(item).context("unknown CHTABLE3 gallery item")?;
        if let Some(reason) = variant.strip_prefix("error:") {
            bail!("CHTABLE3 selection: {reason}");
        }
        let (rows, motion) = variant.split_once(';').context("invalid CHTABLE3 variant")?;
        let rows = rows.split(',').map(|n| n.parse::<usize>().context("invalid CHTABLE3 row")).collect::<Result<Vec<_>>>()?;
        ensure!(rows.first() == Some(&item.pose), "variant belongs to another CHTABLE3 pose");
        let tokens = self.lists[item.list].select(item.root, &rows)?;
        let Some(profile) = self.token_profile(&tokens) else {
            ensure!(motion == "0", "static HG image has no motion {motion}");
            let (layers, skipped_layers) = self.images.layers_with_skipped(&tokens)?;
            let file = self.resource_file("image", &layers[0]).context("selected HG image source missing")?.clone();
            return Ok(Selected {
                file,
                values: BTreeMap::new(),
                motion_label: String::new(),
                group: tokens.first().cloned().unwrap_or_default(),
                layers: Some(layers),
                skipped_layers,
            });
        };
        let choice = tokens.get(1).context("CHTABLE3 selection has no character choice")?;
        let character = profile.characters.get(choice).with_context(|| format!("PFL has no character choice {choice}"))?;
        let action = profile.motions.get(&(choice.clone(), motion.into())).with_context(|| format!("PFL has no motion {choice}/{motion}"))?;
        let selection = self.definition(&action.difference)?.select(tokens.iter().skip(2).enumerate().map(|(i, t)| ((i + 1) as u32, t.as_str())));
        let model = if character.model.rsplit(['/', '\\']).next().unwrap_or_default().contains('.') {
            character.model.clone()
        } else {
            format!("{}.{}", character.model, if self.registry.data_ext.is_empty() { "psz" } else { &self.registry.data_ext })
        };
        let file = self.resource_file("m2psb", &model).ok_or_else(|| MissingModel(model.clone()))?.clone();
        let mut values = match &self.registry.body {
            Some(name) => self.definition(name)?.defaults.clone(),
            None => BTreeMap::new(),
        };
        values.extend(selection.values);
        Ok(Selected { file, values, motion_label: action.label.clone(), group: character.group.clone(), layers: None, skipped_layers: Vec::new() })
    }
}
// Effective loose/patch configuration can be UTF-8 even when the original
// archive member is CP932. Detect per member, as for CS script metadata.
fn config_codepage(bytes: &[u8]) -> Codepage {
    if vnab_core::encoding::clean(bytes, Codepage::Utf8) { Codepage::Utf8 } else { Codepage::Cp932 }
}
fn decode_config(bytes: &[u8]) -> String {
    crate::text::decode(bytes, config_codepage(bytes)).trim_start_matches('\u{feff}').to_owned()
}
fn chtable_paths(source: &str) -> BTreeSet<String> {
    let mut types = BTreeSet::new();
    let mut paths = BTreeSet::new();
    let mut section = String::new();
    let mut columns = Vec::new();
    let mut comment = false;
    let base = |s: &str| s.split('[').next().unwrap_or(s).to_lowercase();
    for line in source.lines() {
        let line = line.trim();
        if comment || line.starts_with("/*") {
            comment = !line.contains("*/");
            continue;
        }
        if line.is_empty() || line.starts_with(';') || line.starts_with("//") {
            continue;
        }
        if let Some(head) = line.strip_prefix('#') {
            let words = crate::tables::words(head);
            section = words.first().cloned().unwrap_or_default().to_uppercase();
            columns = words.into_iter().skip(1).collect();
            continue;
        }
        let words = crate::tables::words(crate::gallery::strip_condition(line));
        let Some(first) = words.first() else { continue };
        if section == "DEFINE" && first.eq_ignore_ascii_case("CHTABLE3") {
            if let Some(name) = words.get(1) {
                types.insert(base(name));
            }
        }
        if section == "OBJECT" && types.contains(&base(first)) {
            if let Some(path) = columns.iter().position(|c| c.eq_ignore_ascii_case("TABLE")).and_then(|i| words.get(i + 1)) {
                paths.insert(path.clone());
            }
        }
    }
    paths
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    #[ignore = "read-only default selection diagnostics for installed games"]
    fn sample_default_choices() -> Result<()> {
        let root = std::path::PathBuf::from(std::env::var_os("VNAB_CS_AUDIT_GAME").context("game")?);
        let table = crate::game::load_vpaths(&root)?;
        let merged = Merged::build(&root, &table, &Task::silent())?;
        let backend = Backend::load(&root, &merged, &table, &Task::silent())?;
        for (i, item) in backend.items.iter().enumerate() {
            let (rows, _) = backend.walk(item, &BTreeMap::new(), false)?;
            let tokens = backend.lists[item.list].select(item.root, &rows)?;
            let key = format!("t{i}");
            let variant = backend.variants_with(&key, &BTreeMap::new())[0].0.clone();
            println!("DEFAULT {key} {} tokens={tokens:?} variant={variant} selected={:?}", item.label, backend.selected(&key, &variant).map(|s| s.file.name));
            if item.label.eq_ignore_ascii_case("StRei01") {
                if let Some(profile) = backend.token_profile(&tokens) {
                    println!("REI_PROFILE {profile:?}");
                }
            }
        }
        Ok(())
    }

    #[test]
    fn hg_slot_zero_is_not_a_model_outfit_when_profile_names_collide() {
        let mut backend = Backend::default();
        backend.registry.profiles.insert("strei01".into(), "rei.pfl".into());
        backend.profiles.insert("rei.pfl".into(), Profile::default());
        let tokens = vec!["StRei01".into(), "0".into(), "a".into()];
        assert!(backend.token_profile(&tokens).is_some());
        backend.images = crate::mixed_selector::ImageCatalog::new(["StRei01_0a.hg3"]);
        assert!(backend.token_profile(&tokens).is_none());
        assert_eq!(backend.images.layers(&tokens).unwrap(), ["StRei01_0a.hg3"]);
    }

    #[test]
    fn coverage_rejects_an_outfit_with_no_declared_actions() {
        let mut backend = Backend::default();
        backend.registry.profiles.insert("pose".into(), "pose.pfl".into());
        backend.profiles.insert("pose.pfl".into(), Profile::default());
        backend.lists.push(CharList::parse_text("#_TOP_\n@ pose\n#pose\npose,0,a\n").unwrap());
        backend.items.push(Item { list: 0, root: 0, pose: 0, label: "pose".into() });
        assert!(backend.motion_ids("t0", &[0]).is_err());
    }

    #[test]
    fn model_labels_accept_utf8_overrides_and_original_cp932() {
        assert_eq!(decode_config("待機".as_bytes()), "待機");
        assert_eq!(decode_config(&[0x91, 0xd2, 0x8b, 0x40]), "待機");
    }
    #[test]
    fn profile_registry_and_real_pattern_labels_drive_choices() {
        let list = CharList::parse_text("#_TOP_\n@ pose@one\n#pose@one\nPose wear@one\n#wear@one\n@,a,b\n@,a,c\n").unwrap();
        let mut backend = Backend::default();
        backend.registry = Registry::parse("#profile\npose different_name.pfl\n").unwrap();
        backend.profiles.insert("different_name.pfl".into(), Profile::parse("#charaname\na body model\n#motname\na 0 待機 test.dif\n").unwrap());
        backend.texts.insert("test.dif".into(), "#pattern\n%1 b ポニー\nx 1\n%1 c 下ろし\nx 0\n".into());
        backend.definitions.insert("test.dif".into(), Difference::parse(&backend.texts["test.dif"]).unwrap());
        backend.lists.push(list);
        backend.items.push(Item { list: 0, root: 0, pose: 0, label: "Pose".into() });
        let facets = backend.facets("t0");
        assert!(facets[0].2[0].1.contains("ポニー"));
        assert!(facets[0].2[1].1.contains("下ろし"));
        assert!(!facets[0].2[0].1.contains("="));
        assert_eq!(backend.variants_with("t0", &BTreeMap::new())[0].0, "0,0;0");
        backend.registry.profiles.clear();
        let variants = backend.variants_with("t0", &BTreeMap::new());
        assert!(backend.selected("t0", &variants[0].0).is_err());
    }
    #[test]
    #[ignore = "read-only real CHTABLE3 binding and model action metadata audit"]
    fn sample_chtable3_bindings_and_actions() -> Result<()> {
        let root = std::path::PathBuf::from(std::env::var_os("VNAB_CS_AUDIT_GAME").context("VNAB_CS_AUDIT_GAME")?);
        let task = Task::silent();
        let table = crate::game::load_vpaths(&root)?;
        let merged = Merged::build(&root, &table, &task)?;
        let backend = Backend::load(&root, &merged, &table, &task)?;
        println!("CHTABLE3 {} poses, {} registered profiles", backend.items.len(), backend.registry.profiles.len());
        for (pose, variant, model, variable, value) in [
            ("StYuuh01al", "4,6,1,1,4,1;0", "styuuh01fal.psz", "face_mouth", 30.0),
            ("Stchit01l", "2,3,1,2,8,1;0", "stchit01gl.psz", "face_cheek", 4.0),
            ("StRei02l", "3,4,1,2,4,4;0", "strei02fl.psz", "face_eyebrow", 30.0),
        ] {
            let id = backend.items.iter().position(|i| i.label.eq_ignore_ascii_case(pose)).context("missing audited pose")?;
            let selected = backend.selected(&format!("t{id}"), variant)?;
            ensure!(selected.file.name.eq_ignore_ascii_case(model), "wrong model {}", selected.file.name);
            ensure!(selected.values.get(variable) == Some(&value), "wrong {variable}");
            println!("BIND {pose} -> {} {variable}={value}", selected.file.source());
            if pose == "StYuuh01al" {
                let bytes = selected.file.read()?;
                let psb = crate::psb::parse(&bytes)?;
                let model = vnab_psb::emote::Model::open(&psb)?;
                println!(
                    "MODEL BASE {:?} OBJECTS {:?}",
                    model.base,
                    model.objects.iter().map(|(group, motions)| (group, motions.keys().collect::<Vec<_>>())).collect::<Vec<_>>()
                );
                let plays = model.plays();
                println!("MODEL ACTION METADATA {plays:?}");
                for ((choice, _), motion) in &backend.profile(&backend.items[id]).unwrap().motions {
                    if choice == "f" {
                        println!("PFL ACTION {} {}", motion.label, motion.difference);
                        ensure!(
                            plays.iter().any(|(label, play)| label == &motion.label && matches!(play, vnab_psb::emote::Play::Timeline(_))),
                            "PFL action missing from PSZ metadata: {}",
                            motion.label
                        );
                    }
                }
            }
        }
        let id = backend.items.iter().position(|i| i.label.eq_ignore_ascii_case("StYuuh01a")).context("missing registered medium pose")?;
        ensure!(backend.profile(&backend.items[id]).is_some(), "CNF medium mapping failed");
        Ok(())
    }
    #[test]
    fn branch_choices_follow_selected_row_and_do_not_reuse_other_section() {
        let list = CharList::parse_text("#_TOP_\n@ pose\n#pose\nnull wear\n#wear\n@ left\n@ right\n#left\nleft_image\n#right\nright_a\nright_b\n").unwrap();
        let mut backend = Backend::default();
        backend.lists.push(list);
        backend.items.push(Item { list: 0, root: 0, pose: 0, label: "null".into() });
        let initial = backend.facets("t0");
        assert_eq!(initial[1].0, "stage1:left");
        let picks = BTreeMap::from([("stage0:wear".into(), "1".into()), ("stage1:left".into(), "0".into())]);
        let changed = backend.facets_with("t0", &picks);
        assert_eq!(changed[1].0, "stage1:right");
        assert_eq!(changed[1].2.len(), 2);
        let variants = backend.variants_with("t0", &picks);
        assert_eq!(variants[0].0, "0,1,0;0");
        assert_eq!(backend.lists[0].select_string(0, &[0, 1, 1]).unwrap(), "right_b");
    }

    #[test]
    fn discovers_only_registered_chtable3_tables() {
        let paths = chtable_paths("#DEFINE\nCHTABLE3 cht\nCHTABLE2 old\n#OBJECT POS TABLE\ncht[0] 1,2 config.int/CharList.cl\nold 0 config.int/old.set\n");
        assert_eq!(paths.into_iter().collect::<Vec<_>>(), ["config.int/CharList.cl"]);
    }
    #[test]
    fn empty_backend_is_safe() {
        let b = Backend::default();
        assert!(b.index().is_empty());
        assert!(b.facets("t0").is_empty());
        assert!(b.variants_with("t0", &BTreeMap::new()).is_empty());
        assert!(b.selected("t0", "0;0").is_err());
    }
}
