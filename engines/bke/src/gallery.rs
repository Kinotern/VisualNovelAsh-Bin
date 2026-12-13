use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;
use std::sync::Arc;

use crate::catalog::Catalog;
use anyhow::{Context, Result, ensure};
use vnab_core::{
    Task,
    browse::Frame,
    engine::{Gallery, GalleryExport, GalleryGroup, GalleryInfo, GalleryItem, GalleryLayer, Shelf},
    log::Cat,
};

struct Record {
    asset: usize,
    group: String,
    shelf: Shelf,
    label: String,
    parts: Vec<crate::gallery_layout::Part>,
    canvas: (u32, u32),
    source: String,
}
pub struct Library {
    catalog: Arc<Catalog>,
    groups: Vec<GalleryGroup>,
    variants: HashMap<String, Vec<(String, String)>>,
    records: HashMap<String, Record>,
    backgrounds: Vec<(String, String)>,
    stamp: String,
}

impl Library {
    pub fn build(catalog: Arc<Catalog>, requested: &str, task: &Task) -> Result<Self> {
        let (language, selected) = catalog.selection(requested)?;
        let mut out = Self {
            stamp: format!("{}:{language}", catalog.stamp),
            catalog,
            groups: Vec::new(),
            variants: HashMap::new(),
            records: HashMap::new(),
            backgrounds: Vec::new(),
        };
        let mut used = HashSet::new();
        let mut cg = Vec::new();
        if let Some(&asset) = selected.get(&crate::names::hash("data/macro/cglist.txt")) {
            let text = crate::format::text(&out.catalog.read(asset, task)?)?;
            for (row, line) in text.lines().enumerate() {
                task.check()?;
                let names: Vec<&str> = line.split(',').map(|s| s.trim().trim_matches('"')).filter(|s| !s.is_empty()).collect();
                let Some(first) = names.first() else {
                    continue;
                };
                let group = format!("cg:{row}");
                for name in &names {
                    let found = ["png", "jpg", "bmp"].into_iter().find_map(|ext| {
                        let path = format!("data/bgimage/{name}.{ext}");
                        selected.get(&crate::names::hash(&path)).copied().filter(|&i| out.catalog.assets[i].kind.media() == vnab_core::browse::Media::Image)
                    });
                    if let Some(id) = found {
                        used.insert(id);
                        out.add(&group, id, name, Shelf::Cg);
                    } else {
                        task.warn(Cat::Viewer, trf!("CG 表缺少图像：{name}", "Missing CG table image: {name}"));
                    }
                }
                let count = out.variants.get(&group).map_or(0, Vec::len);
                if count > 0 {
                    cg.push(GalleryItem::new(group, *first, Some(count)));
                }
            }
        }
        if !cg.is_empty() {
            out.groups.push(GalleryGroup { name: tr!("CG 鉴赏", "CG gallery").into(), shelf: Shelf::Cg, items: cg });
        }

        let layouts = crate::gallery_layout::layouts(&out.catalog, &selected, task)?;
        if !layouts.is_empty() {
            let key = "script:layouts";
            for (i, layout) in layouts.into_iter().enumerate() {
                let variant = format!("{key}:{i}");
                out.variants.entry(key.into()).or_default().push((variant.clone(), layout.name.clone()));
                out.records.insert(
                    variant,
                    Record {
                        asset: layout.parts[0].asset,
                        group: key.into(),
                        shelf: Shelf::Other,
                        label: layout.name,
                        parts: layout.parts,
                        canvas: layout.canvas,
                        source: layout.source,
                    },
                );
            }
            out.groups.push(GalleryGroup {
                name: tr!("剧情组合插画", "Script compositions").into(),
                shelf: Shelf::Other,
                items: vec![GalleryItem::new(key, tr!("章节插画", "Chapter illustrations"), Some(out.variants[key].len()))],
            });
        }
        let mut buckets = BTreeMap::<(u8, String), Vec<usize>>::new();
        for &asset in selected.values() {
            task.check()?;
            let a = &out.catalog.assets[asset];
            if a.kind.media() != vnab_core::browse::Media::Image || used.contains(&asset) {
                continue;
            }
            let (shelf, group) = classify(a.name.as_deref());
            buckets.entry((shelf_id(shelf), group)).or_default().push(asset);
        }
        for ((shelf, group), mut ids) in buckets {
            let shelf = if shelf == 0 { Shelf::Sprite } else { Shelf::Other };
            ids.sort_by_key(|&i| out.catalog.assets[i].label(&out.catalog));
            let key = format!("assets:{group}");
            for asset in ids {
                let label = out.catalog.assets[asset].label(&out.catalog);
                let variant = out.add(&key, asset, &label, shelf);
                if group == "backgrounds" {
                    out.backgrounds.push((variant, label));
                }
            }
            let count = out.variants[&key].len();
            out.groups.push(GalleryGroup { name: group_label(&group), shelf, items: vec![GalleryItem::new(key, group_label(&group), Some(count))] });
        }
        let picture_count = selected.values().filter(|&&i| out.catalog.assets[i].kind.media() == vnab_core::browse::Media::Image).count();
        let covered: HashSet<usize> = out.records.values().map(|r| r.asset).collect();
        ensure!(covered.len() == picture_count, "BKEngine gallery missed image resources");
        task.info(
            Cat::Viewer,
            trf!("图库语言 {language}：收录 {}/{} 张图像", "Gallery language {language}: {}/{} images included", covered.len(), picture_count),
        );
        Ok(out)
    }
    fn add(&mut self, group: &str, asset: usize, label: &str, shelf: Shelf) -> String {
        let key = format!("{group}:{asset}");
        self.variants.entry(group.into()).or_default().push((key.clone(), label.into()));
        self.records.insert(
            key.clone(),
            Record {
                asset,
                group: group.into(),
                shelf,
                label: label.into(),
                parts: vec![crate::gallery_layout::Part { asset, x: 0, y: 0 }],
                canvas: self.catalog.assets[asset].dimensions,
                source: String::new(),
            },
        );
        key
    }
    fn record(&self, item: &str, variant: &str) -> Result<&Record> {
        let r = self.records.get(variant).context("invalid BKEngine gallery image")?;
        ensure!(r.group == item, "BKEngine image does not belong to gallery group");
        Ok(r)
    }
    fn frame(&self, r: &Record, task: &Task) -> Result<Frame> {
        task.check()?;
        if r.parts.len() == 1 {
            return crate::format::frame(&self.catalog.read(r.asset, task)?);
        }
        let mut canvas = image::RgbaImage::new(r.canvas.0, r.canvas.1);
        for part in &r.parts {
            task.check()?;
            let frame = crate::format::frame(&self.catalog.read(part.asset, task)?)?;
            let pixels = image::RgbaImage::from_raw(frame.width, frame.height, frame.pixels).context("invalid layout pixels")?;
            image::imageops::overlay(&mut canvas, &pixels, i64::from(part.x), i64::from(part.y));
        }
        Ok(Frame { width: r.canvas.0, height: r.canvas.1, channels: 4, pixels: canvas.into_raw(), delay_ms: 0 })
    }
}

fn shelf_id(shelf: Shelf) -> u8 {
    if shelf == Shelf::Sprite { 0 } else { 1 }
}
fn classify(name: Option<&str>) -> (Shelf, String) {
    let Some(name) = name else {
        return (Shelf::Other, "unidentified".into());
    };
    if name.starts_with("data/fgimage/") {
        let stem = name.rsplit('/').next().unwrap_or(name).rsplit_once('.').map_or(name, |(s, _)| s);
        let family = stem.rsplit_once('_').filter(|(_, n)| n.chars().all(|c| c.is_ascii_digit())).map_or(stem, |(s, _)| s);
        return (Shelf::Sprite, format!("character:{family}"));
    }
    let group = if name.contains("sunshine500a_a_")
        || ["rains.png", "snows.png", "sakuras.png", "momijis.png", "fireflys.png", "fogs.png"].iter().any(|f| name.ends_with(f))
    {
        "effects"
    } else if name.starts_with("data/others/inter_") {
        "chapter_art"
    } else if name.contains("_thum.") {
        "thumbnails"
    } else if name.starts_with("data/bgimage/") {
        "backgrounds"
    } else if name.starts_with("data/face/") {
        "faces"
    } else if name.starts_with("data/rule/") {
        "transitions"
    } else if name.starts_with("data/map/") {
        "menus"
    } else if name.starts_with("data/image/") || name.starts_with("data/others/") {
        "interface"
    } else {
        "misc"
    };
    (Shelf::Other, group.into())
}
fn group_label(group: &str) -> String {
    if let Some(family) = group.strip_prefix("character:") {
        return family.into();
    }
    match group {
        "characters" => tr!("角色图像", "Character images"),
        "effects" => tr!("特效与动画素材", "Effects and animation assets"),
        "chapter_art" => tr!("章节插画素材", "Chapter illustration assets"),
        "thumbnails" => tr!("鉴赏缩略图", "Gallery thumbnails"),
        "backgrounds" => tr!("背景与插画", "Backgrounds and illustrations"),
        "faces" => tr!("头像与表情素材", "Face assets"),
        "transitions" => tr!("转场素材", "Transition masks"),
        "menus" => tr!("菜单素材", "Menu assets"),
        "interface" => tr!("界面与特效", "Interface and effects"),
        "unidentified" => tr!("待识别图像", "Unidentified images"),
        _ => tr!("其他图像", "Other images"),
    }
    .into()
}

impl Gallery for Library {
    fn index(&self) -> Vec<GalleryGroup> {
        self.groups.clone()
    }
    fn stamp(&self) -> Option<String> {
        Some(self.stamp.clone())
    }
    fn variants(&self, item: &str) -> Vec<(String, String)> {
        self.variants.get(item).cloned().unwrap_or_default()
    }
    fn render(&self, item: &str, variant: &str, task: &Task) -> Result<Vec<Frame>> {
        Ok(vec![self.frame(self.record(item, variant)?, task)?])
    }
    fn backgrounds(&self) -> Vec<(String, String)> {
        self.backgrounds.clone()
    }
    fn background(&self, key: &str) -> Result<Option<Frame>> {
        if !self.backgrounds.iter().any(|(k, _)| k == key) {
            return Ok(None);
        }
        let r = self.records.get(key).context("invalid BKEngine background")?;
        Ok(Some(self.frame(r, &Task::silent())?))
    }
    fn info(&self, item: &str, variant: &str) -> Option<GalleryInfo> {
        let r = self.record(item, variant).ok()?;
        Some(GalleryInfo {
            group: r.group.clone(),
            kind: format!("BKEngine · {}", r.label),
            canvas: r.canvas,
            frames: 1,
            layers: r
                .parts
                .iter()
                .map(|part| {
                    let a = &self.catalog.assets[part.asset];
                    GalleryLayer {
                        name: a.label(&self.catalog),
                        offset: (part.x, part.y),
                        size: a.dimensions,
                        source: self.catalog.packs[a.pack].path.display().to_string(),
                        note: r.source.clone(),
                        ..GalleryLayer::default()
                    }
                })
                .collect(),
            ..GalleryInfo::default()
        })
    }
    fn export(&self, items: &[(String, String)], out: &Path, task: &Task) -> Result<usize> {
        self.export_with(items, out, &GalleryExport::default(), task)
    }
    fn export_with(&self, items: &[(String, String)], out: &Path, options: &GalleryExport, task: &Task) -> Result<usize> {
        let mut completed = 0;
        for (item, variant) in items {
            task.check()?;
            let r = self.record(item, variant)?;
            let result = (|| -> Result<()> {
                let frame = self.frame(r, task)?;
                let mut rgba = image::RgbaImage::from_raw(frame.width, frame.height, frame.pixels).context("invalid BKEngine image pixels")?;
                if options.trim && options.background.is_none() {
                    let mut bounds = (rgba.width(), rgba.height(), 0, 0);
                    for (x, y, p) in rgba.enumerate_pixels() {
                        if p.0[3] != 0 {
                            bounds.0 = bounds.0.min(x);
                            bounds.1 = bounds.1.min(y);
                            bounds.2 = bounds.2.max(x + 1);
                            bounds.3 = bounds.3.max(y + 1);
                        }
                    }
                    if bounds.2 > bounds.0 && bounds.3 > bounds.1 {
                        rgba = image::imageops::crop_imm(&rgba, bounds.0, bounds.1, bounds.2 - bounds.0, bounds.3 - bounds.1).to_image();
                    }
                }
                if let Some(bg) = &options.background {
                    let mut background = image::RgbaImage::from_raw(bg.width, bg.height, bg.to_rgba()?).context("invalid background pixels")?;
                    image::imageops::overlay(&mut background, &rgba, 0, 0);
                    rgba = background;
                }
                let folder = out.join(match r.shelf {
                    Shelf::Sprite => "sprite",
                    Shelf::Cg => "cg",
                    Shelf::Other => "other",
                });
                std::fs::create_dir_all(&folder)?;
                let safe: String = r.label.chars().map(|c| if c.is_control() || "<>:\"/\\|?*".contains(c) { '_' } else { c }).take(100).collect();
                rgba.save(folder.join(format!("{safe}_{}.png", r.asset)))?;
                Ok(())
            })();
            match result {
                Ok(()) => completed += 1,
                Err(error) => {
                    task.check()?;
                    task.warn(Cat::Export, format!("{}: {error:#}", r.label));
                }
            }
        }
        Ok(completed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn unknown_images_are_visible_without_guessing_characters() {
        assert_eq!(classify(None), (Shelf::Other, "unidentified".into()));
        assert_eq!(classify(Some("data/fgimage/hero.png")).0, Shelf::Sprite);
        assert_eq!(classify(Some("data/face/hero.png")).1, "faces");
    }
}
