use crate::catalog::{Catalog, extension, picture, video};
use crate::gallery_classify::{self as classify, Role};
use crate::gallery_composite::Composition;
use anyhow::{Context, Result, ensure};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    path::Path,
    sync::Arc,
};
use vnab_core::{
    Task,
    browse::Frame,
    engine::{Gallery, GalleryExport, GalleryGroup, GalleryInfo, GalleryItem, GalleryLayer, GalleryMedia},
    log::Cat,
};

fn is_picture(a: &crate::catalog::Asset, task: &Task) -> Result<bool> {
    if picture(&a.name) {
        return Ok(true);
    }
    if extension(&a.name) == "chr" {
        return Ok(crate::catalog::image_magic(&a.prefix(64, task)?));
    }
    Ok(false)
}

pub struct Library {
    catalog: Arc<Catalog>,
    groups: Vec<GalleryGroup>,
    variants: HashMap<String, Vec<(String, String)>>,
    records: HashMap<String, (String, usize)>,
    roles: BTreeMap<usize, Role>,
    backgrounds: Vec<(String, String)>,
    composites: BTreeMap<String, Composition>,
}
impl Library {
    pub fn build(root: &Path, task: &Task) -> Result<Self> {
        let c = Arc::new(Catalog::open(root, task)?);
        let mut image_assets = HashSet::new();
        for (i, a) in c.assets.iter().enumerate() {
            task.check()?;
            if is_picture(a, task)? {
                image_assets.insert(i);
            }
        }
        let mut referenced = HashSet::new();
        let mut automatic = HashMap::<String, Vec<usize>>::new();
        for (i, a) in c.assets.iter().enumerate() {
            if image_assets.contains(&i) && extension(&a.name) != "chr" {
                automatic.entry(Path::new(&a.name).file_stem().unwrap_or_default().to_string_lossy().to_ascii_lowercase()).or_default().push(i);
            }
        }
        let usage = regex::Regex::new(r"^\s*(?:scene|show)\s+([^\r\n:]+)")?;
        let declaration = regex::Regex::new(r#"^\s*image\s+(.+?)\s*=\s*(?:Movie\(\s*play\s*=\s*)?["']([^"']+)["']"#)?;
        let mut aliases = HashMap::<String, usize>::new();
        let mut used_names = HashSet::new();
        let mut oversampled_names = false;
        let mut definitions = BTreeMap::<String, (String, String)>::new();
        let definition = regex::Regex::new(r"^\s*image\s+(.+?)\s*=\s*(.+)$")?;
        let character = regex::Regex::new(r#"(?:DynamicCharacter|Character)\s*\([^\r\n]*?\bimage\s*=\s*["']([^"']+)["']"#)?;
        let mut character_tags = HashSet::new();
        let explicit_cg = image_assets.iter().any(|&i| classify::cg_folder(&c.assets[i].name))
            && image_assets.iter().any(|&i| classify::background_folder(&c.assets[i].name));
        let mut scripts = Vec::new();
        let mut graph_values = 0usize;
        for (i, a) in c.assets.iter().enumerate() {
            task.check()?;
            let ext = extension(&a.name);
            if !matches!(ext.as_str(), "rpy" | "rpyc") || a.name.starts_with("tl/") {
                continue;
            }
            if ext == "rpyc" && c.names.contains_key(a.name.trim_end_matches('c')) {
                continue;
            }
            let source = c.script(i, task).with_context(|| a.name.clone())?;
            // FreshWomen supplies this registration function in quad_hd_hack.rpy.
            // It maps name@2.jpg back to the script's logical image name.
            oversampled_names |= source.contains("def _scan_images_directory_2(") && source.contains("base.partition(\"@\")");
            if ext == "rpyc" {
                let graph = crate::script::graph(&a.read(task)?, task)?;
                for (name, expr) in crate::displayable::image_expressions(&graph) {
                    definitions.insert(name, (expr, a.name.clone()));
                }
                if explicit_cg {
                    graph_values = graph_values.saturating_add(graph.values.len());
                    ensure!(graph_values <= 2_000_000, "RenPy scene AST memory limit");
                    scripts.push((a.name.clone(), graph));
                }
            }
            for cap in character.captures_iter(&source) {
                character_tags.insert(cap[1].to_ascii_lowercase());
            }
            for line in source.lines() {
                task.check()?;
                if ext == "rpy"
                    && let Some(cap) = definition.captures(line)
                {
                    definitions.insert(cap[1].trim().into(), (cap[2].trim().into(), a.name.clone()));
                }
                if let Some(cap) = declaration.captures(line)
                    && let Some(asset) = c.resolve(&cap[2])
                {
                    aliases.insert(cap[1].trim().to_ascii_lowercase(), asset);
                }
                if let Some(cap) = usage.captures(line) {
                    let mut words = Vec::new();
                    for word in cap[1].split_whitespace() {
                        if matches!(word, "with" | "at" | "as" | "onlayer" | "zorder" | "behind" | "#") {
                            break;
                        }
                        words.push(word);
                    }
                    let name = words.join(" ").to_ascii_lowercase();
                    if !name.starts_with("screen ") && !name.starts_with("expression ") {
                        used_names.insert(name);
                    }
                }
            }
        }
        for (name, (expr, _)) in &definitions {
            if let Some(path) = crate::displayable::parse_path(expr)
                && let Some(id) = c.resolve(&path)
            {
                aliases.insert(name.to_ascii_lowercase(), id);
            }
        }
        if oversampled_names {
            for (i, a) in c.assets.iter().enumerate() {
                task.check()?;
                if image_assets.contains(&i) && extension(&a.name) != "chr" {
                    let stem = Path::new(&a.name).file_stem().unwrap_or_default().to_string_lossy().to_ascii_lowercase();
                    if let Some((base, _)) = stem.rsplit_once('@').filter(|(_, n)| n.parse::<u32>().is_ok_and(|n| n > 0)) {
                        automatic.entry(base.into()).or_default().push(i);
                    }
                }
            }
        }
        let background_aliases: HashSet<_> = aliases.iter().filter_map(|(name, &id)| classify::background_name(name).then_some(id)).collect();
        let scenes = if scripts.is_empty() { Vec::new() } else { crate::gallery_scene::build(&c, &scripts, &definitions, &aliases, &automatic, task)? };
        let has_scenes = !scenes.is_empty();
        let mut component_ids = HashSet::new();
        let mut recipes = Vec::new();
        for (ordinal, (name, (expr, source))) in definitions.into_iter().enumerate() {
            task.check()?;
            let recipe = match crate::displayable::parse_composite(&expr) {
                Ok(Some(r)) => r,
                Ok(None) => continue,
                Err(e) => {
                    task.warn(Cat::Viewer, format!("{source} / {name}: {e:#}"));
                    continue;
                }
            };
            let tag = name.split_whitespace().next().unwrap_or_default().to_ascii_lowercase();
            let role = if character_tags.contains(&tag) {
                Role::Sprite
            } else if recipe.parts.iter().any(|p| classify::cg_folder(&p.path)) {
                Role::Cg
            } else if classify::background_name(&name) {
                Role::Background
            } else if used_names.contains(&name.to_ascii_lowercase()) && !explicit_cg {
                Role::Cg
            } else {
                Role::Other
            };
            if role == Role::Sprite {
                component_ids.extend(recipe.parts.iter().filter_map(|p| c.resolve(&p.path)));
            }
            recipes.push((ordinal, name, source, recipe, role));
        }
        for name in &used_names {
            if let Some(&i) = aliases.get(name) {
                referenced.insert(i);
            } else if let Some(ids) = automatic.get(name) {
                referenced.extend(ids);
            }
        }
        let mut out = Self {
            catalog: c,
            groups: Vec::new(),
            variants: HashMap::new(),
            records: HashMap::new(),
            roles: BTreeMap::new(),
            backgrounds: Vec::new(),
            composites: BTreeMap::new(),
        };
        let mut buckets = BTreeMap::<(Role, String), Vec<usize>>::new();
        for (i, a) in out.catalog.assets.iter().enumerate() {
            task.check()?;
            if !image_assets.contains(&i) && !video(&a.name) {
                continue;
            }
            let role = if has_scenes && classify::cg_folder(&a.name) {
                Role::CgSource
            } else {
                classify::classify(&a.name, background_aliases.contains(&i), component_ids.contains(&i), referenced.contains(&i), explicit_cg)
            };
            out.roles.insert(i, role);
            if role == Role::Background {
                out.backgrounds.push((i.to_string(), a.name.clone()));
            }
            let path = Path::new(&a.name);
            let parent = path.parent().unwrap_or_else(|| Path::new("")).to_string_lossy().replace('\\', "/");
            buckets.entry((role, parent)).or_default().push(i);
        }
        for ((role, dir), ids) in buckets {
            let mut families = BTreeMap::<String, Vec<usize>>::new();
            for i in ids {
                let name = &out.catalog.assets[i].name;
                let stem = Path::new(name).file_stem().unwrap_or_default().to_string_lossy();
                let logical = if oversampled_names {
                    stem.rsplit_once('@').filter(|(_, n)| n.parse::<u32>().is_ok_and(|n| n > 0)).map_or(stem.as_ref(), |(s, _)| s)
                } else {
                    stem.as_ref()
                };
                let family =
                    logical.rsplit_once('_').filter(|(_, s)| !s.is_empty() && s.chars().all(|c| c.is_ascii_digit())).map_or(logical, |(s, _)| s).to_owned();
                families.entry(family).or_default().push(i);
            }
            let mut items = Vec::new();
            for (family, ids) in families {
                let key = format!("{}/{dir}/{family}", role as u8);
                let count = ids.len();
                for i in ids {
                    let variant = i.to_string();
                    out.records.insert(variant.clone(), (key.clone(), i));
                    out.variants.entry(key.clone()).or_default().push((variant, out.catalog.assets[i].name.clone()));
                }
                items.push(GalleryItem::new(key, family, Some(count)));
            }
            out.groups.push(GalleryGroup { name: role.group(&dir), shelf: role.shelf(), items });
        }
        let expected = image_assets.len() + out.catalog.assets.iter().filter(|a| video(&a.name)).count();
        ensure!(out.records.len() == expected, "RenPy gallery coverage mismatch");
        let mut defined_groups = BTreeMap::<(Role, String), Vec<(String, String)>>::new();
        for (ordinal, name, source, recipe, role) in recipes {
            task.check()?;
            let r = Composition::new(&out.catalog, name.clone(), source, recipe, role.shelf(), ordinal);
            let key = format!("image:{name}");
            if role == Role::Background && r.problem.is_none() {
                out.backgrounds.push((key.clone(), name.clone()));
            }
            defined_groups.entry((role, r.group.clone())).or_default().push((key.clone(), name));
            out.composites.insert(key, r);
        }
        let mut categories = BTreeMap::<Role, Vec<GalleryItem>>::new();
        for ((role, group), variants) in defined_groups {
            let first = &out.composites[&variants[0].0];
            categories.entry(role).or_default().push(GalleryItem::new(&group, first.name.split_whitespace().next().unwrap_or("image"), Some(variants.len())));
            out.variants.insert(group, variants);
        }
        for (role, items) in categories {
            out.groups.push(GalleryGroup { name: format!("{} · {}", role.title(), tr!("图像定义", "Image definitions")), shelf: role.shelf(), items });
        }
        let mut scene_items = BTreeMap::<String, Vec<(String, String)>>::new();
        for (i, scene) in scenes.into_iter().enumerate() {
            let key = format!("scene:{i}");
            scene_items.entry(scene.group.clone()).or_default().push((key.clone(), scene.name.clone()));
            out.composites.insert(key, scene);
        }
        let mut items = Vec::new();
        for (group, variants) in scene_items {
            let label = group.strip_prefix("scene-cg/").unwrap_or(&group);
            items.push(GalleryItem::new(&group, label, Some(variants.len())));
            out.variants.insert(group, variants);
        }
        if !items.is_empty() {
            out.groups.push(GalleryGroup { name: tr!("CG · 剧情组合", "CG · Scene assemblies").into(), shelf: vnab_core::engine::Shelf::Cg, items });
        }
        task.info(Cat::Viewer, trf!("Ren’Py 静态组合：{} 项", "Ren’Py static compositions: {}", out.composites.len()));
        task.info(
            Cat::Viewer,
            trf!(
                "Ren’Py 图库：{} 张图像、{} 段视频；{} 项有剧情引用",
                "Ren’Py gallery: {} images, {} videos; {} assets referenced by scenes",
                image_assets.len(),
                out.catalog.assets.iter().filter(|a| video(&a.name)).count(),
                referenced.len()
            ),
        );
        Ok(out)
    }
    fn composition(&self, item: &str, variant: &str) -> Result<Option<&Composition>> {
        if let Some(r) = self.composites.get(variant) {
            ensure!(r.group == item, "RenPy composition does not belong to group");
            Ok(Some(r))
        } else {
            Ok(None)
        }
    }
    fn asset(&self, item: &str, variant: &str) -> Result<usize> {
        let (group, id) = self.records.get(variant).context("invalid RenPy gallery variant")?;
        ensure!(group == item, "RenPy variant does not belong to group");
        Ok(*id)
    }
}
impl Gallery for Library {
    fn index(&self) -> Vec<GalleryGroup> {
        self.groups.clone()
    }
    fn variants(&self, item: &str) -> Vec<(String, String)> {
        self.variants.get(item).cloned().unwrap_or_default()
    }
    fn render(&self, item: &str, variant: &str, task: &Task) -> Result<Vec<Frame>> {
        if let Some(r) = self.composition(item, variant)? {
            return Ok(vec![r.frame(&self.catalog, task)?]);
        }
        let a = &self.catalog.assets[self.asset(item, variant)?];
        if video(&a.name) { Ok(vec![vnab_core::media::video_frame(&a.movie()?, 720)?]) } else { Ok(vec![a.frame(task)?]) }
    }
    fn media(&self, item: &str, variant: &str, task: &Task) -> Result<Option<GalleryMedia>> {
        task.check()?;
        if self.composition(item, variant)?.is_some() {
            return Ok(None);
        }
        let a = &self.catalog.assets[self.asset(item, variant)?];
        if video(&a.name) { Ok(Some(GalleryMedia::Video(a.movie()?))) } else { Ok(None) }
    }
    fn backgrounds(&self) -> Vec<(String, String)> {
        self.backgrounds.clone()
    }
    fn background(&self, key: &str) -> Result<Option<Frame>> {
        if !self.backgrounds.iter().any(|(k, _)| k == key) {
            return Ok(None);
        }
        if let Ok(i) = key.parse::<usize>() {
            return Ok(Some(self.catalog.assets[i].frame(&Task::silent())?));
        }
        let r = self.composites.get(key).context("invalid RenPy background")?;
        Ok(Some(r.frame(&self.catalog, &Task::silent())?))
    }
    fn info(&self, item: &str, variant: &str) -> Option<GalleryInfo> {
        if let Some(r) = self.composition(item, variant).ok()? {
            return Some(r.info(&self.catalog));
        }
        let i = self.asset(item, variant).ok()?;
        let a = &self.catalog.assets[i];
        Some(GalleryInfo {
            group: item.into(),
            kind: self.roles.get(&i).copied().unwrap_or(Role::Other).title().into(),
            canvas: (0, 0),
            frames: 1,
            layers: vec![GalleryLayer { name: a.name.clone(), source: self.catalog.root.display().to_string(), ..Default::default() }],
            problem: None,
        })
    }
    fn export(&self, items: &[(String, String)], out: &Path, task: &Task) -> Result<usize> {
        self.export_with(items, out, &GalleryExport::default(), task)
    }
    fn export_with(&self, items: &[(String, String)], out: &Path, options: &GalleryExport, task: &Task) -> Result<usize> {
        let mut done = 0;
        for (item, variant) in items {
            task.check()?;
            if let Some(r) = self.composition(item, variant)? {
                match r.export(&self.catalog, out, options, task) {
                    Ok(()) => done += 1,
                    Err(e) => {
                        task.check()?;
                        task.warn(Cat::Export, format!("{}: {e:#}", r.name));
                    }
                }
                continue;
            }
            let i = self.asset(item, variant)?;
            let a = &self.catalog.assets[i];
            let result = (|| -> Result<()> {
                // Preserve original relative paths: no collisions between scenes with equal basenames.
                let dest = out.join(&a.name);
                std::fs::create_dir_all(dest.parent().context("export parent missing")?)?;
                if options.trim || options.background.is_some() {
                    ensure!(!video(&a.name), "视频请使用原始导出 / export video without image options");
                    let dest = dest.with_file_name(format!("{}.png", dest.file_name().unwrap_or_default().to_string_lossy()));
                    crate::gallery_composite::save_frame(a.frame(task)?, &dest, options, task)?;
                } else {
                    std::fs::write(dest, a.read(task)?)?;
                }
                Ok(())
            })();
            match result {
                Ok(()) => done += 1,
                Err(e) => {
                    task.check()?;
                    task.warn(Cat::Export, format!("{}: {e:#}", a.name));
                }
            }
        }
        Ok(done)
    }
}
