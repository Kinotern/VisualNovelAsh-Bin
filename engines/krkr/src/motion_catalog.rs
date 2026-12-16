//! KAGEX E-mote model presets and CG script references.
//!
//! This is an index of declared model files and numeric presets. It deliberately
//! does not synthesize a complete CG when a script has no verified layout.

use std::collections::{BTreeMap, HashMap};

use anyhow::Result;
use vnab_core::{engine::Shelf, task::Task};

use crate::{game::Game, mstand};

mod append;

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct MemberRef {
    pub archive: usize,
    pub index: usize,
    pub path: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Source {
    /// Definition member (mstand, preset, CG list or source script).
    pub definition: Option<MemberRef>,
    pub line: Option<usize>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VariantKind {
    Face,
    Pose,
    Motion,
}

impl Default for VariantKind {
    fn default() -> Self {
        Self::Face
    }
}

#[derive(Debug, Clone, Default)]
pub struct Variant {
    pub kind: VariantKind,
    pub label: String,
    pub values: BTreeMap<String, f64>,
    /// A non-empty list replaces the entry's files; empty means inherit them.
    pub files: Vec<MemberRef>,
    pub timeline: Option<String>,
    pub problem: Vec<String>,
}

#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct Actor {
    pub person: String,
    pub dress: Option<String>,
    pub pose: Option<String>,
    pub files: Vec<MemberRef>,
    pub values: BTreeMap<String, f64>,
    pub position: Option<[f64; 3]>,
    pub timeline: Option<String>,
    /// 鉴赏界面显式列出的互斥时间线，不自动同时启动。
    pub timelines: Vec<String>,
    pub problem: Vec<String>,
}

#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct CgScene {
    pub script: Option<MemberRef>,
    pub category: String,
    pub label: String,
    pub actors: Vec<Actor>,
    pub images: Vec<MemberRef>,
    /// 原始相机和图层命令，保留以供核验已解析的布局。
    pub layout: Vec<String>,
    pub(crate) view: crate::motion_scene::layout::Layout,
}

#[derive(Debug, Clone)]
pub struct Entry {
    pub title: String,
    pub group: String,
    pub person: Option<String>,
    pub dress: Option<String>,
    pub pose: Option<String>,
    pub files: Vec<MemberRef>,
    pub values: BTreeMap<String, f64>,
    pub variants: Vec<Variant>,
    pub shelf: Shelf,
    pub problem: Vec<String>,
    pub scene: Option<CgScene>,
    pub timeline: Option<String>,
    pub source: Source,
}

#[derive(Debug, Default)]
pub struct Catalog {
    pub entries: Vec<Entry>,
    pub problems: Vec<String>,
}

impl Catalog {
    /// Read stand definitions, numeric face/pose/motion presets and explicit
    /// CG script references from the effective game member table.
    pub fn load(game: &Game, task: &Task) -> Result<Self> {
        let members = game.members();
        let append = append::Rules::load(game)?;
        let mut catalog = Self::default();
        let mut preset_map: HashMap<String, Vec<Variant>> = HashMap::new();
        let presets: Vec<_> =
            members.iter().filter(|(name, _)| matches!(ext(name).as_str(), "face" | "pose" | "motion")).map(|(name, at)| ((*name).to_owned(), *at)).collect();
        let definitions: Vec<_> = members
            .iter()
            .filter(|(name, _)| ext(name) == "mstand" && !append.is_fragment(game, name))
            .flat_map(|(name, _)| {
                let person = stem(name).to_owned();
                append.sources(game, name).into_iter().map(move |at| (person.clone(), at))
            })
            .collect();
        task.stage(tr!("整理立绘与 CG 定义", "Organizing sprite and CG definitions"), (presets.len() + definitions.len()) as u64);
        for (path, (a, i)) in presets {
            task.check()?;
            let kind = match ext(&path).as_str() {
                "face" => VariantKind::Face,
                "pose" => VariantKind::Pose,
                _ => VariantKind::Motion,
            };
            let values = match read_values(game, a, i, &path) {
                Ok(values) => values,
                Err(e) => {
                    catalog.problems.push(format!("{}: {e:#}", path));
                    task.advance(1);
                    continue;
                }
            };
            let (person, label) = preset_identity(&path);
            preset_map.entry(person).or_default().push(Variant { kind, label, values, ..Variant::default() });
            task.advance(1);
        }
        for variants in preset_map.values_mut() {
            variants.sort_by(|a, b| (a.kind as u8, &a.label).cmp(&(b.kind as u8, &b.label)));
        }

        for (person, (a, i)) in definitions {
            task.check()?;
            let src = member_ref(game, a, i);
            let path = src.path.clone();
            let text = match read_text(game, a, i, &path) {
                Ok(t) => t,
                Err(e) => {
                    catalog.problems.push(format!("{}: {e:#}", path));
                    task.advance(1);
                    continue;
                }
            };
            match mstand::parse(&text) {
                Ok(def) => {
                    for dress in def.dresses {
                        let mut problem = Vec::new();
                        let files = resolve_files(game, &dress.files, &mut problem);
                        let mut values = BTreeMap::new();
                        problem.extend(parse_options(&dress.options, &mut values));
                        catalog.entries.push(Entry {
                            title: dress.name.clone(),
                            group: person.clone(),
                            person: Some(person.clone()),
                            dress: Some(dress.name),
                            pose: (!dress.pose.is_empty()).then_some(dress.pose),
                            files,
                            values,
                            variants: preset_map.get(&person).cloned().unwrap_or_default(),
                            shelf: Shelf::Sprite,
                            problem,
                            scene: None,
                            timeline: None,
                            source: Source { definition: Some(src.clone()), line: Some(dress.line) },
                        });
                    }
                }
                Err(e) => catalog.problems.push(format!("{path}: {e:#}")),
            }
            task.advance(1);
        }

        // cglist's third column names the viewer script; every *cgN label is a
        // distinct scene state, with later actor updates replacing that actor.
        for (a, i) in append.sources(game, "cglist.csv") {
            let source = member_ref(game, a, i);
            match read_text(game, a, i, &source.path) {
                Ok(table) => {
                    let rows: Vec<_> = table.lines().enumerate().collect();
                    task.stage(tr!("整理立绘与 CG 定义", "Organizing sprite and CG definitions"), rows.len() as u64);
                    for (line, row) in rows {
                        task.check()?;
                        task.advance(1);
                        let fields = csv_row(row.trim_start_matches('\u{feff}'));
                        if fields.len() < 3 || fields[0].trim().is_empty() || fields[0].trim_start().starts_with(['#', ':', '*']) {
                            continue;
                        }
                        let script_name = fields[2].trim();
                        if script_name.is_empty() {
                            continue;
                        }
                        let script_path = format!("scenario/cgview/{script_name}.ks");
                        let Some((sa, si)) = game.find(&script_path).or_else(|| game.find(&format!("{script_name}.ks"))) else {
                            catalog.problems.push(trf!("{}:{}：缺少剧本 {}", "{}:{}: missing script {}", source.path, line + 1, script_path));
                            continue;
                        };
                        let script_ref = member_ref(game, sa, si);
                        let script = match read_text(game, sa, si, &script_path) {
                            Ok(s) => s,
                            Err(e) => {
                                catalog.problems.push(format!("{}: {e:#}", script_ref.path));
                                continue;
                            }
                        };
                        let (group, title) = fields.get(4).map_or((script_name, script_name), |s| {
                            let (group, title) = s.split_once('|').unwrap_or((script_name, s.as_str()));
                            (group.trim(), title.trim())
                        });
                        let category = fields.get(1).map_or("", |s| s.trim());
                        let states = cg_states(&script, game, &catalog.entries);
                        for state in states {
                            if state.actors.is_empty() && state.view.images.is_empty() {
                                continue;
                            }
                            let scene = CgScene {
                                script: Some(script_ref.clone()),
                                category: category.to_owned(),
                                label: state.label.clone(),
                                actors: state.actors,
                                images: state.images,
                                layout: state.layout,
                                view: state.view,
                            };
                            let missing = scene.actors.iter().any(|actor| !actor.problem.is_empty());
                            catalog.entries.push(Entry {
                                title: if state.label.is_empty() { title.to_owned() } else { format!("{title} · {}", state.label) },
                                group: group.to_owned(),
                                person: None,
                                dress: None,
                                pose: None,
                                files: Vec::new(),
                                values: BTreeMap::new(),
                                variants: Vec::new(),
                                shelf: Shelf::Cg,
                                problem: if missing {
                                    vec![
                                        tr!(
                                            "一个或多个角色的模型引用未解析；仍保留已解析角色。",
                                            "One or more actor model references could not be resolved; resolved actors are retained."
                                        )
                                        .to_owned(),
                                    ]
                                } else {
                                    Vec::new()
                                },
                                scene: Some(scene),
                                timeline: None,
                                source: Source { definition: Some(source.clone()), line: Some(line + 1) },
                            });
                        }
                    }
                }
                Err(e) => catalog.problems.push(format!("{}: {e:#}", source.path)),
            }
        }
        // Only mark mstand aliases as CG when a cgview explicitly selected an
        // event PSB from the game's ev/ tree. Shared daily outfits stay sprites.
        let selected: std::collections::HashSet<_> = catalog
            .entries
            .iter()
            .filter_map(|entry| entry.scene.as_ref())
            .flat_map(|scene| scene.actors.iter())
            .flat_map(|actor| actor.files.iter())
            .map(|file| (file.archive, file.index))
            .collect();
        for entry in catalog.entries.iter_mut().filter(|entry| entry.scene.is_none()) {
            if entry.files.iter().any(|file| {
                selected.contains(&(file.archive, file.index))
                    && (file.path.to_ascii_lowercase().contains("/ev/")
                        || file.path.to_ascii_lowercase().contains(">ev/")
                        || entry.dress.as_deref().is_some_and(|dress| event_alias(dress, &file.path)))
            }) {
                entry.shelf = Shelf::Cg;
            }
        }
        Ok(catalog)
    }
}

#[derive(Default, Clone)]
struct CgState {
    label: String,
    actors: Vec<Actor>,
    images: Vec<MemberRef>,
    layout: Vec<String>,
    presented: bool,
    touched: bool,
    view: crate::motion_scene::layout::Layout,
}

fn cg_states(text: &str, game: &Game, catalog: &[Entry]) -> Vec<CgState> {
    let mut result = Vec::new();
    let mut active: Option<CgState> = None;
    let mut inherited = CgState::default();
    for raw in text.lines() {
        let line = raw.trim();
        if let Some(label) = line.strip_prefix('*').and_then(|s| s.strip_suffix('|')) {
            if let Some(state) = active.take() {
                inherited = state.clone();
                result.push(state);
            }
            if label.starts_with("cg") && label[2..].chars().all(|c| c.is_ascii_digit()) {
                let mut next = inherited.clone();
                next.label = label.to_owned();
                next.presented = false;
                next.touched = false;
                for actor in &mut next.actors {
                    actor.timelines.clear();
                }
                active = Some(next);
            }
            continue;
        }
        let Some(state) = active.as_mut() else { continue };
        if is_script_comment(line) {
            continue;
        }
        if line.starts_with("@allimage delete") && !state.presented {
            state.touched = true;
            state.view.clear();
            state.actors.clear();
            state.images.clear();
            state.layout.clear();
            continue;
        }
        // 复用 KAG 标签解析以保留引号内的值；宏定义不在 cgN 区段内。
        for (_, item) in crate::ks::items(line) {
            if let crate::ks::Item::Tag { name, args } = item {
                if name == "CG鑑賞実行" {
                    state.presented = true;
                }
                if name.starts_with("CG鑑賞E-mote") {
                    add_timeline_choices(&mut state.actors, &args);
                }
                if !state.presented
                    && (name == "ENV" || name == "bg" || name.strip_prefix("fg").is_some_and(|s| !s.is_empty() && s.bytes().all(|c| c.is_ascii_digit())))
                {
                    state.touched = true;
                    state.layout.push(line.to_owned());
                    if name == "ENV" {
                        state.view.env(&args);
                    } else {
                        state.view.image(game, name, &args);
                    }
                    state.images = state.view.images.values().map(|v| v.source.clone()).collect();
                }
            }
        }
        if !line.starts_with('@') || line.starts_with("@[") || line.starts_with("@ENV") || line.starts_with("@begin") || line.starts_with("@end") {
            continue;
        }
        let mut words = line[1..].split_whitespace();
        let person = words.next().unwrap_or_default();
        let kind = words.next().unwrap_or_default();
        if let Some(value) = kind.strip_prefix("timelines=").or_else(|| kind.strip_prefix("timeline=")) {
            if let Some(actor) = state.actors.iter_mut().find(|actor| actor.person == person) {
                let value = value.trim_matches(['\'', '"']);
                if !value.is_empty() && !actor.timelines.iter().any(|v| v == value) {
                    actor.timelines.push(value.to_owned());
                }
                if !state.presented {
                    state.touched = true;
                    actor.timeline = (!value.is_empty()).then(|| value.to_owned());
                }
            }
            continue;
        }
        if person.is_empty() || kind != "立" || state.presented {
            continue;
        }
        state.touched = true;
        let model = words.next().unwrap_or_default();
        let params: Vec<(&str, &str)> = words.clone().filter_map(|word| word.split_once('=')).collect();
        state.view.actor(game, person, &params);
        let mut values = BTreeMap::new();
        let mut coords = [None, None, None];
        let mut timeline = None;
        for word in words {
            let Some((key, value)) = word.trim_matches([';', '"']).split_once('=') else { continue };
            let value = value.trim_matches(['\'', '"']);
            if key == "timelines" || key == "timeline" {
                timeline = Some(value.to_owned());
                continue;
            }
            if let Some(v) = crate::motion_scene::numeric(value) {
                if v.is_finite() {
                    match key {
                        "xpos" => coords[0] = Some(v),
                        "ypos" => coords[1] = Some(v),
                        "zpos" => coords[2] = Some(v),
                        key if key.starts_with('$') => {
                            values.insert(key[1..].to_owned(), v);
                        }
                        _ => {}
                    }
                }
            }
        }
        let mut problem = Vec::new();
        let anchor = if model.is_empty() { Vec::new() } else { resolve_files(game, &[format!("{model}.psb")], &mut problem) };
        let mut dress = None;
        let mut pose = None;
        let mut files = anchor.clone();
        let mut defaults = BTreeMap::new();
        if let Some(entry) = catalog.iter().rev().find(|entry| {
            entry.person.as_deref() == Some(person)
                && (entry.dress.as_deref() == Some(model)
                    || (!anchor.is_empty() && entry.files.iter().any(|f| f.archive == anchor[0].archive && f.index == anchor[0].index)))
        }) {
            files = entry.files.clone();
            dress = entry.dress.clone();
            pose = entry.pose.clone();
            defaults.clone_from(&entry.values);
            problem = entry.problem.clone();
        } else if anchor.is_empty() && !model.is_empty() {
            problem.push(tr!("角色没有可解析的 PSB 文件。", "The actor has no resolvable PSB model file.").to_owned());
        }
        if !model.is_empty() && dress.is_none() {
            dress = Some(model.to_owned());
        }
        defaults.extend(values);
        let position = coords.iter().all(Option::is_some).then(|| [coords[0].unwrap(), coords[1].unwrap(), coords[2].unwrap()]);
        let actor = Actor { person: person.to_owned(), dress, pose, files, values: defaults, position, timeline, problem, timelines: Vec::new() };
        if let Some(existing) = state.actors.iter_mut().find(|a| a.person == actor.person) {
            let replace_bundle = actor.dress.is_some() && actor.dress != existing.dress;
            merge_actor_update(existing, actor, replace_bundle, coords);
        } else {
            state.actors.push(actor);
        }
    }
    if let Some(state) = active {
        result.push(state);
    }
    result.retain(|state| state.touched || state.presented);
    result
}

fn is_script_comment(line: &str) -> bool {
    line.starts_with(';')
}

fn add_timeline_choices(actors: &mut [Actor], args: &[(&str, &str)]) {
    let get = |key| args.iter().find(|(k, _)| *k == key).map(|(_, value)| *value);
    let (Some(person), Some(list)) = (get("target"), get("tl")) else { return };
    let Some(actor) = actors.iter_mut().find(|actor| actor.person == person) else { return };
    for name in list.split(':').map(|v| v.trim().trim_matches(['\'', '"'])).filter(|v| !v.is_empty() && !v.starts_with(['%', '&'])) {
        if !actor.timelines.iter().any(|v| v == name) {
            actor.timelines.push(name.to_owned());
        }
    }
}

fn merge_actor_update(existing: &mut Actor, update: Actor, replace_bundle: bool, coords: [Option<f64>; 3]) {
    if replace_bundle {
        existing.files = update.files;
        existing.dress = update.dress;
        existing.pose = update.pose;
        existing.values = update.values;
        existing.problem = update.problem;
        existing.timeline = None;
        existing.timelines.clear();
    } else {
        existing.values.extend(update.values);
        for problem in update.problem {
            if !existing.problem.contains(&problem) {
                existing.problem.push(problem);
            }
        }
    }
    if update.position.is_some() {
        existing.position = update.position;
    } else if coords.iter().any(Option::is_some) {
        if let Some(old) = existing.position.as_mut() {
            for (idx, next) in coords.iter().enumerate() {
                if let Some(v) = next {
                    old[idx] = *v;
                }
            }
        }
    }
    if update.timeline.is_some() {
        existing.timeline = update.timeline;
    }
    for timeline in update.timelines {
        if !existing.timelines.contains(&timeline) {
            existing.timelines.push(timeline);
        }
    }
}

fn read_values(game: &Game, a: usize, i: usize, path: &str) -> Result<BTreeMap<String, f64>> {
    let text = read_text(game, a, i, path)?;
    Ok(parse_numeric_values(&text))
}

fn parse_numeric_values(text: &str) -> BTreeMap<String, f64> {
    let mut values = BTreeMap::new();
    for line in text.lines().map(str::trim).filter(|s| !s.is_empty() && !s.starts_with('#')) {
        let Some((value, name)) = line.split_once('#') else { continue };
        let (Ok(value), name) = (value.trim().parse::<f64>(), name.trim()) else { continue };
        if !value.is_finite() {
            continue;
        }
        if !name.is_empty() {
            values.insert(name.to_owned(), value);
        }
    }
    values
}

pub(crate) fn read_text(game: &Game, a: usize, i: usize, name: &str) -> Result<String> {
    let bytes = game.archive(a)?.read(i)?;
    Ok(game.script_text(name, &bytes, None)?.0)
}

fn resolve_files(game: &Game, names: &[String], problem: &mut Vec<String>) -> Vec<MemberRef> {
    names
        .iter()
        .filter_map(|name| {
            let mut candidates = vec![name.clone()];
            // The E-mote loader's established model lookup aliases bare model
            // basenames to dx_<basename>; keep it scoped to the declared basename.
            let leaf = name.rsplit(['/', '\\']).next().unwrap_or(name);
            if !leaf.starts_with("dx_") {
                let dx_name = format!("dx_{leaf}");
                if let Some((dir, _)) = name.rsplit_once(['/', '\\']) {
                    candidates.insert(0, format!("{dir}/{dx_name}"));
                } else {
                    candidates.insert(0, dx_name);
                }
            }
            for candidate in candidates {
                if let Some((a, i)) = game.find(&candidate) {
                    if game.archives.get(a).and_then(|ar| ar.entries.get(i)).is_some_and(|e| ext(&e.name) == "psb") {
                        return Some(member_ref(game, a, i));
                    }
                }
            }
            problem.push(trf!("缺少 PSB 引用：{}", "Missing PSB reference: {}", name));
            None
        })
        .collect()
}

fn event_alias(dress: &str, path: &str) -> bool {
    let name = stem(path);
    dress.eq_ignore_ascii_case(name.strip_prefix("dx_").unwrap_or(name))
}

pub(crate) fn member_ref(game: &Game, a: usize, i: usize) -> MemberRef {
    let path = game.engine_path(a, i).or_else(|| game.archives.get(a)?.entries.get(i).map(|e| e.name.clone())).unwrap_or_default();
    MemberRef { archive: a, index: i, path }
}

fn preset_identity(path: &str) -> (String, String) {
    let file = path.split_once('>').map_or(path, |(_, p)| p).rsplit(['/', '\\']).next().unwrap_or(path);
    let label = file.rsplit_once('.').map_or(file, |(s, _)| s);
    let (person, label) = label.split_once('_').unwrap_or((label, label));
    (person.to_owned(), label.to_owned())
}

fn ext(path: &str) -> String {
    path.rsplit_once('.').map_or("", |(_, e)| e).to_ascii_lowercase()
}
fn stem(path: &str) -> &str {
    let path = path.split_once('>').map_or(path, |(_, p)| p);
    path.rsplit(['/', '\\']).next().unwrap_or(path).rsplit_once('.').map_or(path, |(s, _)| s)
}

fn csv_row(line: &str) -> Vec<String> {
    let mut row = Vec::new();
    let mut field = String::new();
    let mut quoted = false;
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '"' if quoted && chars.peek() == Some(&'"') => {
                field.push('"');
                chars.next();
            }
            '"' => quoted = !quoted,
            ',' if !quoted => {
                row.push(std::mem::take(&mut field));
            }
            _ => field.push(c),
        }
    }
    row.push(field);
    row
}

fn parse_options(options: &[String], values: &mut BTreeMap<String, f64>) -> Vec<String> {
    let mut problems = Vec::new();
    for option in options.iter().map(|s| s.trim()).filter(|s| !s.is_empty()) {
        let Some((name, raw)) = option.split_once('=') else {
            problems.push(trf!("无法解释的 mstand 选项：{}", "Unparsed mstand option: {}", option));
            continue;
        };
        let name = name.trim().trim_start_matches('$');
        match raw.trim().parse::<f64>() {
            Ok(value) if value.is_finite() && !name.is_empty() => {
                values.insert(name.to_owned(), value);
            }
            _ => problems.push(trf!("非数值或无效的 mstand 选项：{}", "Non-numeric or invalid mstand option: {}", option)),
        }
    }
    problems
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numeric_presets_keep_finite_value_hash_pairs() {
        let values = parse_numeric_values("0#face_talk\n-2.5#body_LR\nNaN#bad\nnot-a-number#skip\n");
        assert_eq!(values.get("face_talk"), Some(&0.0));
        assert_eq!(values.get("body_LR"), Some(&-2.5));
        assert_eq!(values.len(), 2);
    }

    #[test]
    fn mstand_options_are_atomic_numeric_values() {
        let mut values = BTreeMap::new();
        let problems = parse_options(&["$hat=1".into(), "$face=unknown".into()], &mut values);
        assert_eq!(values.get("hat"), Some(&1.0));
        assert_eq!(problems.len(), 1);
    }

    #[test]
    fn comments_are_not_script_commands() {
        assert!(is_script_comment(";@れいな timelines=walk"));
        assert!(!is_script_comment("@れいな 立 dx_れいな.psb"));
    }

    #[test]
    fn cg_selector_timelines_are_scoped_single_choices() {
        let mut actors = vec![Actor { person: "A".into(), ..Actor::default() }, Actor { person: "B".into(), ..Actor::default() }];
        for (_, item) in
            crate::ks::items(";[CG鑑賞E-mote target=A tl=wrong]\n[CG鑑賞E-mote target=A tl=\"'':walk:smile:walk\"]\n[CG鑑賞E-mote_b target=B tl=\"'':wave\"]")
        {
            if let crate::ks::Item::Tag { name, args } = item {
                if name.starts_with("CG鑑賞E-mote") {
                    add_timeline_choices(&mut actors, &args);
                }
            }
        }
        assert_eq!(actors[0].timelines, ["walk", "smile"]);
        assert_eq!(actors[1].timelines, ["wave"]);
        assert!(actors.iter().all(|actor| actor.timeline.is_none()));
    }

    #[test]
    fn actor_outfit_switch_replaces_defaults_but_local_update_extends() {
        let mut actor = Actor { dress: Some("制服".into()), ..Actor::default() };
        actor.values.insert("face_eye_open".into(), 4.0);
        actor.values.insert("arm_type".into(), 1.0);
        let mut local = Actor { dress: Some("制服".into()), ..Actor::default() };
        local.values.insert("face_mouth".into(), 2.0);
        merge_actor_update(&mut actor, local, false, [None; 3]);
        assert_eq!(actor.values.len(), 3);

        let mut outfit = Actor { dress: Some("裸".into()), ..Actor::default() };
        outfit.values.insert("arm_type".into(), 0.0);
        merge_actor_update(&mut actor, outfit, true, [None; 3]);
        assert_eq!(actor.values, BTreeMap::from([("arm_type".into(), 0.0)]));
    }

    #[test]
    fn scenes_inherit_layout_but_freeze_before_interaction_and_skip_placeholders() {
        let temp = crate::game::tests::make("cg-layout-inherit");
        let game = Game::open(Some(temp.0.clone()), Some(temp.0.join("work"))).unwrap();
        let script = "*cg1|\n@allimage delete\n@ENV camerax=12\n@A 立 missing xpos=10 ypos=365-400 zpos=2 rotate=-25 $face=1\n[CG鑑賞実行]\n@A 立 changed xpos=999 ypos=999 zpos=9 $face=99\n*cg2|\n@A timelines=second\n[CG鑑賞実行]\n*cg3|\n; placeholder\n*cg4|\n@allimage delete\n@A 立 different xpos=0 ypos=0 zpos=0 $face=2\n[CG鑑賞実行]";
        let states = cg_states(script, &game, &[]);
        assert_eq!(states.iter().map(|s| s.label.as_str()).collect::<Vec<_>>(), ["cg1", "cg2", "cg4"]);
        assert_eq!(states[0].actors[0].values.get("face"), Some(&1.0));
        assert_eq!(states[1].actors[0].timeline.as_deref(), Some("second"));
        assert_eq!(states[1].view.actors["A"].y, -35.0);
        assert_eq!(states[1].view.actors["A"].x, 10.0);
        assert_eq!(states[1].view.camera.x, 12.0);
        assert_eq!(states[2].actors[0].values.get("face"), Some(&2.0));
        assert_eq!(states[2].view.actors.len(), 1);
    }

    #[test]
    fn cg_table_fields_respect_quoted_commas() {
        assert_eq!(
            csv_row("thumbnail, category, script, flag, \"group|title, detail\""),
            vec!["thumbnail".to_owned(), " category".to_owned(), " script".to_owned(), " flag".to_owned(), " group|title, detail".to_owned(),]
        );
    }

    #[test]
    fn root_level_cg_alias_is_not_a_daily_outfit() {
        assert!(event_alias("ふかみh3a1", "patch_append3.xp3>dx_ふかみh3a1.psb"));
        assert!(event_alias("共通09c", "patch2.xp3>dx_共通09c.psb"));
        assert!(!event_alias("制服", "patch2.xp3>dx_ふかみ_制服.psb"));
    }
}
