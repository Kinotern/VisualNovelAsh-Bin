//! Artemis image tables and individually selected E-mote timelines.
use crate::{catalog::Catalog, game::extension};
use anyhow::{Context, Result, ensure};
use std::{
    collections::{BTreeMap, HashSet},
    path::Path,
    sync::Arc,
};
use vnab_core::{
    Task,
    browse::Frame,
    engine::{Gallery, GalleryGroup, GalleryItem, Shelf},
};
use vnab_psb::{
    emote::{self, Package},
    psb::Psb,
};
/// Literal rows from Artemis' native `csv.extra_cgmode` declaration.
/// Missing members are retained as evidence, never substituted with another diff.
pub(crate) struct CgDeclarations {
    pub sets: usize,
    pub resources: Vec<String>,
    pub missing: Vec<String>,
}
/// Opt into the sequel's verified folder rule by its explicit public configuration title.
fn sequel_cg_folders(catalog: &Catalog, task: &Task) -> Result<bool> {
    for language in ["en", "ja", "cn", "tw"] {
        let name = format!("system/table/list_windows_{language}.tbl");
        if catalog.resolve(&name).is_err() {
            continue;
        }
        let bytes = catalog.read(&name, task)?;
        let source = vnab_core::encoding::decode(&bytes, vnab_core::encoding::Codepage::Utf8);
        if let Ok(Some(title)) = crate::lua::string_assignment(&source, "gametitle") {
            return Ok(title == "NUKITASHI2");
        }
    }
    Ok(false)
}
pub(crate) fn declared_cg(catalog: &Catalog, task: &Task) -> Result<Option<CgDeclarations>> {
    let name = "system/table/list_windows.tbl";
    if catalog.resolve(name).is_err() {
        return Ok(None);
    }
    let bytes = catalog.read(name, task)?;
    ensure!(bytes.len() <= 4 << 20, "CG declaration table exceeds limit");
    let source = std::str::from_utf8(&bytes)?;
    let Some(table) = crate::lua::assignment(source, "extra_cgmode")? else { return Ok(None) };
    let mpath = crate::lua::assignment(source, "mpath")?;
    let cg_dir = mpath.as_ref().and_then(|v| v.get("image")).and_then(|v| v.get("cg")).and_then(|v| v.text()).unwrap_or("ev");
    ensure!(matches!(cg_dir, "ev" | "cg"), "unsupported CG namespace");
    let sized_folders = sequel_cg_folders(catalog, task)?;
    let mut out = CgDeclarations { sets: 0, resources: Vec::new(), missing: Vec::new() };
    let mut seen = HashSet::new();
    for (set, row) in table.fields().context("CG table expected")? {
        task.check()?;
        let set = set.as_deref().context("CG set name missing")?;
        ensure!(!set.is_empty() && set.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_' || c == b'-'), "invalid CG set");
        let fields = row.positional();
        ensure!(fields.len() >= 3 && fields[0].int().is_some() && fields[1].int().is_some(), "invalid CG row");
        out.sets += 1;
        ensure!(out.sets <= 4096, "too many CG sets");
        for value in &fields[2..] {
            let file = value.text().context("CG filename must be literal")?;
            ensure!(!file.is_empty() && file.bytes().all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-')), "invalid CG filename");
            let base = if file.starts_with("sd") {
                format!("image/sd/{set}/{file}")
            } else if file.starts_with("bg") {
                format!("image/bg/{file}")
            } else {
                let mut folder = set.to_owned();
                if sized_folders {
                    if file.contains("_l") {
                        folder.push_str("_l");
                    }
                    if file.contains("_1l") {
                        folder.push('l');
                    }
                }
                format!("image/{cg_dir}/{folder}/{file}")
            };
            if !seen.insert(base.to_lowercase()) {
                continue;
            }
            if let Some(found) = ["ipt", "png", "jpg"].iter().map(|ext| format!("{base}.{ext}")).find(|p| catalog.resolve(p).is_ok()) {
                out.resources.push(found);
            } else {
                out.missing.push(base);
            }
            ensure!(out.resources.len() + out.missing.len() <= 65536, "too many CG variants");
        }
    }
    ensure!(out.sets > 0, "empty CG declaration table");
    Ok(Some(out))
}

pub struct Library {
    pub catalog: Arc<Catalog>,
    groups: Vec<GalleryGroup>,
    assets: BTreeMap<String, bool>,
    sprites: crate::sprites::Sprites,
    problems: BTreeMap<String, String>,
    animations: BTreeMap<String, Arc<crate::ipt_animation::Player>>,
}
impl Library {
    pub fn open(root: &Path, task: &Task) -> Result<Self> {
        Self::from_catalog(Arc::new(Catalog::open(root, task)?), task)
    }
    pub fn from_catalog(catalog: Arc<Catalog>, task: &Task) -> Result<Self> {
        let sprites = crate::sprites::Sprites::load(&catalog, task)?;
        let (tests, story_problems): (Vec<_>, Vec<_>) =
            sprites.problems.iter().partition(|p| crate::cg_story::is_test_script(p.split(": ").next().unwrap_or(p)));
        if !story_problems.is_empty() {
            task.warn_list(vnab_core::log::Cat::Note, tr!("部分立绘声明无法解析", "Some sprite declarations could not be parsed"), &story_problems);
        }
        if !tests.is_empty() {
            task.info(
                vnab_core::log::Cat::Note,
                trf!(
                    "测试脚本有 {} 项立绘诊断，未计为正式剧情缺图",
                    "{} sprite diagnostics from test scripts; not counted as missing story images",
                    tests.len()
                ),
            );
            for diagnostic in tests {
                task.info(vnab_core::log::Cat::Note, diagnostic.to_owned());
            }
        }
        let has_sprites = !sprites.index().is_empty();
        let declared = declared_cg(&catalog, task)?;
        if let Some(declared) = &declared
            && !declared.missing.is_empty()
        {
            task.warn_list(
                vnab_core::log::Cat::Note,
                trf!("{} 个鉴赏表引用未匹配，请查看明细", "{} gallery table references could not be matched; see details", declared.missing.len()),
                &declared.missing,
            );
        }
        let official: HashSet<_> = declared.as_ref().into_iter().flat_map(|d| &d.resources).map(|s| s.to_lowercase()).collect();
        let story = if sequel_cg_folders(&catalog, task)? { crate::cg_story::load(&catalog, task)? } else { crate::cg_story::Index::default() };
        if !story.problems.is_empty() {
            task.warn_list(
                vnab_core::log::Cat::Note,
                tr!("部分剧情 CG 引用未能匹配", "Some story CG references could not be matched"),
                &story.problems.iter().collect::<Vec<_>>(),
            );
        }
        let mut buckets = BTreeMap::<(u8, String), Vec<GalleryItem>>::new();
        let mut assets = BTreeMap::new();
        let mut names: Vec<_> = catalog.names().map(str::to_owned).collect();
        names.sort();
        let mut declarations = HashSet::new();
        let mut problems = BTreeMap::new();
        let mut animations = BTreeMap::new();
        for name in &names {
            task.check()?;
            if extension(name) == "ipt" && crate::ipt::is_image(&catalog.read(name, task)?) {
                declarations.insert(name.to_lowercase());
                match catalog.check_image_sources(name, task).and_then(|()| crate::ipt_animation::Player::open(catalog.clone(), name, task)) {
                    Ok(Some(player)) => {
                        animations.insert(name.clone(), player);
                    }
                    Ok(None) => {}
                    Err(e) => {
                        problems.insert(name.clone(), format!("{e:#}"));
                    }
                }
            }
        }
        for name in names {
            task.check()?;
            let ext = extension(&name);
            let model = ext == "psb";
            if !model && !matches!(ext.as_str(), "png" | "jpg" | "jpeg" | "bmp" | "webp" | "ipt") {
                continue;
            }
            if ext == "ipt" && !declarations.contains(&name.to_lowercase()) {
                continue;
            }
            let lower = name.to_lowercase();
            let paired =
                matches!(ext.as_str(), "png" | "jpg" | "jpeg") && lower.rsplit_once('.').is_some_and(|(stem, _)| declarations.contains(&format!("{stem}.ipt")));
            let (shelf, group) = if official.contains(&lower) {
                (1, "CG")
            } else if story.resources.contains_key(&lower) {
                (1, tr!("剧情 CG", "Story CG"))
            } else if declared.is_some() && (lower.starts_with("image/ev/") || lower.starts_with("image/cg/") || lower.starts_with("image/sd/")) {
                (2, if paired { "CG 原始切片" } else { "未列入鉴赏的事件图像" })
            } else if (lower.starts_with("image/ev/") || lower.starts_with("image/cg/")) && paired {
                (2, "CG 原始切片")
            } else if lower.starts_with("image/fg/") {
                if has_sprites { (2, "立绘原始部件") } else { (0, "立绘 / E-mote") }
            } else if lower.starts_with("image/ev/") || lower.starts_with("image/cg/") {
                (1, "CG")
            } else if lower.starts_with("image/bg/") {
                (2, "背景")
            } else if lower.starts_with("image/anime/") {
                (2, tr!("动画与特效", "Animation and effects"))
            } else if lower.starts_with("image/evmask/") || lower.starts_with("image/mask/") {
                (2, tr!("图像遮罩", "Image masks"))
            } else if lower.starts_with("image/rule/") {
                (2, tr!("转场遮罩", "Transition masks"))
            } else if lower.starts_with("image/thumb/") {
                (2, tr!("缩略图", "Thumbnails"))
            } else {
                (2, "其他图像")
            };
            buckets.entry((shelf, group.into())).or_default().push(GalleryItem::new(
                name.clone(),
                name.rsplit('/').next().unwrap_or(&name),
                if model { None } else { Some(animations.get(&name).map_or(1, |p| p.len() + 1)) },
            ));
            assets.insert(name, model);
        }
        let mut groups: Vec<GalleryGroup> = buckets
            .into_iter()
            .map(|((shelf, name), items)| GalleryGroup {
                name,
                shelf: match shelf {
                    0 => Shelf::Sprite,
                    1 => Shelf::Cg,
                    _ => Shelf::Other,
                },
                items,
            })
            .collect();
        groups.extend(sprites.index());
        if !problems.is_empty() {
            task.warn_list(
                vnab_core::log::Cat::Note,
                tr!("部分图像缺少合成源", "Some images have missing composition sources"),
                &problems.iter().map(|(n, e)| format!("{n}: {e}")).collect::<Vec<_>>(),
            );
        }
        Ok(Self { catalog, groups, assets, sprites, problems, animations })
    }
    pub fn package(&self, name: &str, task: &Task) -> Result<Arc<Package>> {
        Self::package_catalog(&self.catalog, name, task)
    }
    fn package_catalog(catalog: &Catalog, name: &str, task: &Task) -> Result<Arc<Package>> {
        let m = catalog.resolve(name)?;
        let key = m.stamp()?;
        emote::cached(&key, || {
            task.check()?;
            Ok(Arc::new(Psb::parse(&m.read(task)?)?))
        })
    }
    pub fn preview(&self, name: &str, variant: &str, max: u32, task: &Task) -> Result<Vec<Frame>> {
        if let Some(player) = self.animations.get(name) {
            let mut f = player.frame(player.variant(variant)?, task)?;
            f.delay_ms = 0;
            return Ok(vec![f]);
        }
        Self::preview_catalog(&self.catalog, name, variant, max, task)
    }
    /// Preview a selected resource without rebuilding the gallery index.
    pub fn preview_catalog(catalog: &Catalog, name: &str, variant: &str, max: u32, task: &Task) -> Result<Vec<Frame>> {
        if extension(name) != "psb" {
            if let Some(player) = crate::ipt_animation::Player::open(Arc::new(catalog.clone()), name, task)? {
                let mut f = player.frame(player.variant(variant)?, task)?;
                f.delay_ms = 0;
                return Ok(vec![f]);
            }
            return catalog.render(name, task);
        }
        let p = Self::package_catalog(catalog, name, task)?;
        let plays = p.model.plays();
        let idx: usize = variant.parse().context("invalid E-mote variant")?;
        let (_, play) = plays.get(idx).context("E-mote variant no longer exists")?;
        let (images, delay) = p.preview_frames(play, max, task)?;
        Ok(images.into_iter().map(|im| Frame { width: im.width, height: im.height, channels: 4, pixels: im.rgba, delay_ms: delay }).collect())
    }
}
impl Gallery for Library {
    fn stamp(&self) -> Option<String> {
        self.catalog.stamp()
    }
    fn index(&self) -> Vec<GalleryGroup> {
        self.groups.clone()
    }
    fn facets(&self, item: &str) -> Vec<vnab_core::engine::Facet> {
        self.sprites.facets(item)
    }
    fn variants_with(&self, item: &str, selected: &BTreeMap<String, String>) -> Vec<(String, String)> {
        if self.sprites.has(item) { self.sprites.variants(item, selected) } else { self.variants(item) }
    }
    fn info(&self, item: &str, variant: &str) -> Option<vnab_core::engine::GalleryInfo> {
        if self.sprites.has(item) {
            self.sprites.info(&self.catalog, item, variant).ok()
        } else if let Some(player) = self.animations.get(item) {
            player.info(variant).ok()
        } else {
            self.problems.get(item).map(|e| vnab_core::engine::GalleryInfo { problem: Some(e.clone()), ..Default::default() })
        }
    }
    fn variants(&self, item: &str) -> Vec<(String, String)> {
        if self.sprites.has(item) {
            return self.sprites.variants(item, &BTreeMap::new());
        }
        if let Some(player) = self.animations.get(item) {
            return player.variants();
        }
        match self.assets.get(item) {
            Some(true) => self
                .package(item, &Task::silent())
                .map(|p| p.model.plays().into_iter().enumerate().map(|(i, (label, _))| (i.to_string(), label)).collect())
                .unwrap_or_else(|_| vec![("0".into(), "模型加载失败（选择查看原因）".into())]),
            Some(false) => vec![("0".into(), "图像".into())],
            None => vec![],
        }
    }
    fn render(&self, item: &str, variant: &str, task: &Task) -> Result<Vec<Frame>> {
        if self.sprites.has(item) {
            return Ok(vec![self.sprites.render(&self.catalog, item, variant, task)?]);
        }
        ensure!(self.assets.contains_key(item), "unknown gallery asset");
        self.preview(item, variant, 1920, task)
    }
    fn media(&self, item: &str, variant: &str, _task: &Task) -> Result<Option<vnab_core::engine::GalleryMedia>> {
        if let Some(player) = self.animations.get(item)
            && variant == "0"
        {
            return Ok(Some(vnab_core::engine::GalleryMedia::Scene(player.scene())));
        }
        Ok(None)
    }
    fn thumb(&self, item: &str, variant: &str, max: u32) -> Result<Option<Frame>> {
        if let Some(player) = self.animations.get(item) {
            return Ok(Some(player.thumbnail(variant, max)?));
        }
        if self.assets.get(item) != Some(&true) {
            return Ok(None);
        }
        let p = self.package(item, &Task::silent())?;
        let plays = p.model.plays();
        let (_, play) = plays.get(variant.parse::<usize>()?).context("unknown timeline")?;
        let im = p.still(play, max, &Task::silent())?;
        Ok(Some(Frame { width: im.width, height: im.height, channels: 4, pixels: im.rgba, delay_ms: 0 }))
    }
    fn backgrounds(&self) -> Vec<(String, String)> {
        self.assets.keys().filter(|s| s.to_lowercase().starts_with("image/bg/")).map(|s| (s.clone(), s.rsplit('/').next().unwrap_or(s).to_owned())).collect()
    }
    fn background(&self, key: &str) -> Result<Option<Frame>> {
        ensure!(self.backgrounds().iter().any(|(k, _)| k == key), "unknown background");
        Ok(self.preview(key, "0", 1920, &Task::silent())?.into_iter().next())
    }
    fn export(&self, items: &[(String, String)], out: &Path, task: &Task) -> Result<usize> {
        self.export_with(items, out, &Default::default(), task)
    }
    fn export_with(&self, items: &[(String, String)], out: &Path, options: &vnab_core::engine::GalleryExport, task: &Task) -> Result<usize> {
        let mut count = 0;
        for (i, (name, variant)) in items.iter().enumerate() {
            task.check()?;
            let frame = if self.sprites.has(name) {
                self.sprites.render(&self.catalog, name, variant, task)?
            } else if let Some(player) = self.animations.get(name) {
                player.frame(player.variant(variant)?, task)?
            } else if self.assets.get(name) == Some(&true) {
                self.thumb(name, variant, 8192)?.context("empty model")?
            } else {
                self.catalog.render(name, task)?.into_iter().next().context("empty image")?
            };
            let frame = if let Some(bg) = &options.background {
                vnab_kit::frame::over_background(&frame, bg)?
            } else if options.trim {
                vnab_kit::frame::trimmed(&frame)?
            } else {
                frame
            };
            frame.check()?;
            let rgba = image::RgbaImage::from_raw(frame.width, frame.height, frame.pixels).context("invalid RGBA")?;
            let mut stamp = vnab_core::cache::Stamp::new("artemis-export", 1);
            stamp.str(name);
            stamp.str(variant);
            vnab_core::fsx::write_atomic_with(&out.join(format!("{}-{}.png", i, stamp.finish_hex())), |f| {
                image::DynamicImage::ImageRgba8(rgba).write_to(f, image::ImageFormat::Png)?;
                Ok(())
            })?;
            count += 1;
        }
        Ok(count)
    }
}
