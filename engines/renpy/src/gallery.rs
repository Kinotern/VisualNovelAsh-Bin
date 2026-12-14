use crate::catalog::{Catalog, extension, picture, video};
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
    engine::{Gallery, GalleryExport, GalleryGroup, GalleryInfo, GalleryItem, GalleryLayer, GalleryMedia, Shelf},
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
    referenced: HashSet<usize>,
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
        for name in &used_names {
            if let Some(&i) = aliases.get(name) {
                referenced.insert(i);
            } else if let Some(ids) = automatic.get(name) {
                referenced.extend(ids);
            }
        }
        let mut out = Self { catalog: c, groups: Vec::new(), variants: HashMap::new(), records: HashMap::new(), referenced, composites: BTreeMap::new() };
        let mut buckets = BTreeMap::<(u8, String), Vec<usize>>::new();
        for (i, a) in out.catalog.assets.iter().enumerate() {
            task.check()?;
            if !image_assets.contains(&i) && !video(&a.name) {
                continue;
            }
            let low = a.name.to_ascii_lowercase();
            let shelf = if low.starts_with("gui/") || low.contains("/ui/") {
                2
            } else if extension(&a.name) != "chr" && (low.starts_with("sprites/") || low.starts_with("characters/")) {
                0
            } else if out.referenced.contains(&i) {
                1
            } else {
                2
            };
            let path = Path::new(&a.name);
            let parent = path.parent().unwrap_or_else(|| Path::new("")).to_string_lossy().replace('\\', "/");
            buckets.entry((shelf, parent)).or_default().push(i);
        }
        for ((shelf, dir), ids) in buckets {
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
                let key = format!("{shelf}/{dir}/{family}");
                let count = ids.len();
                for i in ids {
                    let variant = i.to_string();
                    out.records.insert(variant.clone(), (key.clone(), i));
                    out.variants.entry(key.clone()).or_default().push((variant, out.catalog.assets[i].name.clone()));
                }
                items.push(GalleryItem::new(key, family, Some(count)));
            }
            out.groups.push(GalleryGroup {
                name: if dir.is_empty() { tr!("根目录素材", "Root assets").into() } else { dir },
                shelf: match shelf {
                    0 => Shelf::Sprite,
                    1 => Shelf::Cg,
                    _ => Shelf::Other,
                },
                items,
            });
        }
        let expected = image_assets.len() + out.catalog.assets.iter().filter(|a| video(&a.name)).count();
        ensure!(out.records.len() == expected, "RenPy gallery coverage mismatch");
        let mut defined_groups = BTreeMap::<String, Vec<(String, String)>>::new();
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
            let shelf = if character_tags.contains(&tag) {
                Shelf::Sprite
            } else if used_names.contains(&name.to_ascii_lowercase()) {
                Shelf::Cg
            } else {
                Shelf::Other
            };
            let r = Composition::new(&out.catalog, name.clone(), source, recipe, shelf, ordinal);
            let key = format!("image:{name}");
            defined_groups.entry(r.group.clone()).or_default().push((key.clone(), name));
            out.composites.insert(key, r);
        }
        let mut categories = BTreeMap::<u8, (Shelf, Vec<GalleryItem>)>::new();
        for (group, variants) in defined_groups {
            let first = &out.composites[&variants[0].0];
            let id = match first.shelf {
                Shelf::Sprite => 0,
                Shelf::Cg => 1,
                Shelf::Other => 2,
            };
            categories.entry(id).or_insert_with(|| (first.shelf, Vec::new())).1.push(GalleryItem::new(
                &group,
                first.name.split_whitespace().next().unwrap_or("image"),
                Some(variants.len()),
            ));
            out.variants.insert(group, variants);
        }
        for (_, (shelf, items)) in categories {
            out.groups.push(GalleryGroup { name: tr!("图像定义", "Image definitions").into(), shelf, items });
        }
        task.info(Cat::Viewer, trf!("Ren’Py 静态组合：{} 项", "Ren’Py static compositions: {}", out.composites.len()));
        task.info(
            Cat::Viewer,
            trf!(
                "Ren’Py 图库：{} 张图像、{} 段视频；{} 项有剧情引用",
                "Ren’Py gallery: {} images, {} videos; {} assets referenced by scenes",
                image_assets.len(),
                out.catalog.assets.iter().filter(|a| video(&a.name)).count(),
                out.referenced.len()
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
        Vec::new()
    }
    fn background(&self, _: &str) -> Result<Option<Frame>> {
        Ok(None)
    }
    fn info(&self, item: &str, variant: &str) -> Option<GalleryInfo> {
        if let Some(r) = self.composition(item, variant).ok()? {
            return Some(r.info(&self.catalog));
        }
        let i = self.asset(item, variant).ok()?;
        let a = &self.catalog.assets[i];
        Some(GalleryInfo {
            group: item.into(),
            kind: if self.referenced.contains(&i) { tr!("剧情引用图像", "Scene reference") } else { tr!("独立素材", "Individual asset") }.into(),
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
