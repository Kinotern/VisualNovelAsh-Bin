//! NVLUnity gallery: one Sprite entry per image, decoded only when displayed.
use std::collections::{BTreeMap, HashMap};
use std::path::Path;
use std::sync::Arc;

use anyhow::{Context, Result, ensure};
use vnab_core::Task;
use vnab_core::browse::Frame;
use vnab_core::engine::{Gallery, GalleryGroup, GalleryInfo, GalleryItem, Game, Shelf};
use vnab_core::log::Cat;
use vnab_unity as unity;

use crate::bundle::Bundle;
use crate::game::{NvlUnityGame, Parsed, quick_name, sprite_frame};

struct Record {
    source: usize,
    index: usize,
    name: String,
    group: String,
    shelf: Shelf,
}

struct Source {
    parsed: Arc<Parsed>,
    node: usize,
}

pub struct NvlGallery {
    sources: Vec<Source>,
    groups: Vec<GalleryGroup>,
    variants: HashMap<String, Vec<(String, String)>>,
    records: HashMap<String, Record>,
    backgrounds: Vec<(String, String)>,
    stamp: String,
}

fn shelf_id(shelf: Shelf) -> u8 {
    match shelf {
        Shelf::Sprite => 0,
        Shelf::Cg => 1,
        Shelf::Other => 2,
    }
}

fn shelf_dir(shelf: Shelf) -> &'static str {
    match shelf {
        Shelf::Sprite => "sprite",
        Shelf::Cg => "cg",
        Shelf::Other => "other",
    }
}

/// Unknown names stay in Other; gallery classification must never discard assets.
fn classify(game: &str, name: &str) -> (Shelf, String) {
    let low = name.to_ascii_lowercase();
    if low.contains("_thum") || low.contains("cgthum") {
        return (Shelf::Other, "thumbnails".into());
    }
    match game {
        "Tiny Snow" => {
            if low.starts_with("scfig") || low.starts_with("spexfig") {
                return (Shelf::Sprite, low.split('_').next().unwrap_or(&low).to_owned());
            }
            if low.starts_with("cbcg") {
                let group = if low.starts_with("cbcgold") {
                    "cbcgold"
                } else if low.starts_with("cbcgsp") {
                    "cbcgsp"
                } else {
                    low.split('_').next().unwrap_or(&low)
                };
                return (Shelf::Cg, group.to_owned());
            }
            if low.starts_with("spexcg") || low.starts_with("excgfig") {
                return (Shelf::Cg, low.chars().take_while(|c| !c.is_ascii_digit()).collect());
            }
            if low.starts_with("scbackground") || low.starts_with("bgstaff") {
                return (Shelf::Other, "backgrounds".into());
            }
        }
        "Epiphyllum in Love" => {
            if low.starts_with("fig") {
                return (Shelf::Sprite, low.split('_').next().unwrap_or(&low).to_owned());
            }
            if low.starts_with("thcg") || low.starts_with("thmov") || low.starts_with("vcr") {
                return (Shelf::Cg, low.split('_').next().unwrap_or(&low).chars().take_while(|c| !c.is_ascii_digit()).collect());
            }
            if low.starts_with("thbg") {
                return (Shelf::Other, "backgrounds".into());
            }
        }
        "Dream Ending" => {
            if low.starts_with("mmfig") {
                let mut parts = low.split('_');
                let prefix = parts.next().unwrap_or("mmfig");
                let pose = parts.next().unwrap_or("");
                return (Shelf::Sprite, if pose.len() == 2 { format!("{prefix}_{pose}") } else { prefix.to_owned() });
            }
            if low.starts_with("figa") || low.starts_with("figb") || low.starts_with("figc") {
                return (Shelf::Sprite, low.split('_').next().unwrap_or(&low).to_owned());
            }
            if low.starts_with("mmcg") || low.starts_with("mmqcg") || low.starts_with("cgas") {
                return (Shelf::Cg, low.chars().take_while(|c| !c.is_ascii_digit()).collect());
            }
            if low.starts_with("mmbg") || low.starts_with("background") {
                return (Shelf::Other, "backgrounds".into());
            }
        }
        _ => {}
    }
    if low.starts_with("gf")
        || low.starts_with("rongtit")
        || low.starts_with("num")
        || low.starts_with("sys")
        || low.starts_with("dia")
        || low.starts_with("option")
        || low.starts_with("title")
    {
        return (Shelf::Other, "ui".into());
    }
    (Shelf::Other, "misc".into())
}

fn group_label(name: &str) -> String {
    match name {
        "thumbnails" => tr!("鉴赏缩略图", "Gallery thumbnails").into(),
        "backgrounds" => tr!("背景", "Backgrounds").into(),
        "ui" => tr!("界面素材", "UI assets").into(),
        "misc" => tr!("其他素材", "Other assets").into(),
        _ => name.to_owned(),
    }
}

impl NvlGallery {
    fn build(game: &NvlUnityGame, task: &Task) -> Result<Self> {
        let (title, dir) = crate::engine::resource_dir(game.root()).context("未找到 NVLUnity 资源目录")?;
        let mut paths = vec![dir.join("textures.nvldata")];
        let patch = dir.join("patch.nvldata");
        if patch.is_file() {
            paths.push(patch);
        }
        let mut sources = Vec::new();
        let mut stamp_parts = Vec::new();
        let mut buckets: BTreeMap<(u8, String), Vec<(String, String)>> = BTreeMap::new();
        let mut records = HashMap::new();
        let mut backgrounds = Vec::new();
        for path in paths {
            task.check()?;
            let bundle = Bundle::open(&path).with_context(|| path.display().to_string())?;
            ensure!(bundle.profile_name == title, "{} 的资源密钥不属于 {title}", path.display());
            let node = bundle
                .nodes
                .iter()
                .position(|n| !n.name.ends_with(".resS") && !n.name.ends_with(".resource"))
                .with_context(|| format!("{} 没有 SerializedFile 节点", path.display()))?;
            let parsed = game.parsed(&path, node)?;
            let source = sources.len();
            for (index, obj) in parsed.ser.objects.iter().enumerate() {
                task.check()?;
                if parsed.ser.type_of(obj).is_none_or(|ty| ty.class_id != unity::class_id::SPRITE) {
                    continue;
                }
                let raw = parsed.ser.object_bytes(&parsed.data, obj)?;
                let name = quick_name(raw).unwrap_or_else(|| format!("PathID {}", obj.path_id));
                let (shelf, group_name) = classify(title, &name);
                let group = format!("{}:{group_name}", shelf_dir(shelf));
                let key = format!("sprite:{source}:{index}");
                buckets.entry((shelf_id(shelf), group_name.clone())).or_default().push((key.clone(), name.clone()));
                if group_name == "backgrounds" {
                    backgrounds.push((key.clone(), name.clone()));
                }
                records.insert(key, Record { source, index, name, group, shelf });
            }
            sources.push(Source { parsed, node });
            let meta = std::fs::metadata(&path)?;
            let modified = meta.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| d.as_nanos());
            stamp_parts.push(format!("{}:{}:{modified}", path.display(), meta.len()));
        }
        let mut groups = Vec::new();
        let mut variants = HashMap::new();
        for shelf in Shelf::ALL {
            let mut items = Vec::new();
            for ((_, name), mut members) in buckets.iter().filter(|((id, _), _)| *id == shelf_id(shelf)).map(|(key, value)| (key.clone(), value.clone())) {
                members.sort_by(|a, b| a.1.cmp(&b.1));
                let group = format!("{}:{name}", shelf_dir(shelf));
                items.push(GalleryItem::new(group.clone(), group_label(&name), Some(members.len())));
                variants.insert(group, members);
            }
            if !items.is_empty() {
                groups.push(GalleryGroup { name: shelf.title().into(), shelf, items });
            }
        }
        backgrounds.sort_by(|a, b| a.1.cmp(&b.1));
        ensure!(!records.is_empty(), "NVLUnity 图片资源中没有 Sprite 对象");
        let stamp = format!("nvlunity-gallery-v2:{}", stamp_parts.join("|"));
        Ok(Self { sources, groups, variants, records, backgrounds, stamp })
    }

    fn value(&self, record: &Record) -> Result<unity::Value> {
        let parsed = &self.sources.get(record.source).context("Sprite 资源来源索引越界")?.parsed;
        let obj = parsed.ser.objects.get(record.index).context("Sprite 对象索引越界")?;
        let ty = parsed.ser.type_of(obj).context("Sprite 类型缺失")?;
        let tree = ty.node.as_ref().or_else(|| unity::fallback_tree(&parsed.ser.unity_version, ty.class_id)).context("Sprite 类型树缺失")?;
        unity::read_object(tree, parsed.ser.object_bytes(&parsed.data, obj)?)
    }

    fn frame(&self, key: &str, task: &Task) -> Result<Frame> {
        task.check()?;
        let record = self.records.get(key).context("图库中没有此 Sprite")?;
        let source = self.sources.get(record.source).context("Sprite 资源来源索引越界")?;
        sprite_frame(&source.parsed, source.node, &self.value(record)?)
    }
}

impl Gallery for NvlGallery {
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
        let record = self.records.get(variant).context("图库中没有此图像")?;
        ensure!(record.group == item, "图像不属于所选分组");
        Ok(vec![self.frame(variant, task)?])
    }

    fn backgrounds(&self) -> Vec<(String, String)> {
        self.backgrounds.clone()
    }

    fn background(&self, key: &str) -> Result<Option<Frame>> {
        Ok(Some(self.frame(key, &Task::silent())?))
    }

    fn info(&self, item: &str, variant: &str) -> Option<GalleryInfo> {
        let record = self.records.get(variant)?;
        if record.group != item {
            return None;
        }
        let value = self.value(record).ok()?;
        let rect = value.get("m_Rect")?;
        let width = rect.get("width")?.as_u64()? as u32;
        let height = rect.get("height")?.as_u64()? as u32;
        Some(GalleryInfo {
            group: group_label(item.split_once(':')?.1),
            kind: format!("Unity Sprite · {}", record.name),
            canvas: (width, height),
            frames: 1,
            ..GalleryInfo::default()
        })
    }

    fn export(&self, items: &[(String, String)], out: &Path, task: &Task) -> Result<usize> {
        let mut completed = 0;
        for (item, variant) in items {
            task.check()?;
            let Some(record) = self.records.get(variant) else { continue };
            if record.group != *item {
                continue;
            }
            let result = (|| -> Result<()> {
                let frame = self.frame(variant, task)?;
                let folder = out.join(shelf_dir(record.shelf));
                std::fs::create_dir_all(&folder)?;
                let safe: String = record.name.chars().map(|c| if c.is_control() || "<>:\"/\\|?*".contains(c) { '_' } else { c }).collect();
                let path = folder.join(format!("{safe}_{}_{}.png", record.source, record.index));
                let file = std::fs::File::create(path)?;
                let mut encoder = png::Encoder::new(std::io::BufWriter::new(file), frame.width, frame.height);
                encoder.set_color(png::ColorType::Rgba);
                encoder.set_depth(png::BitDepth::Eight);
                let mut writer = encoder.write_header()?;
                writer.write_image_data(&frame.pixels)?;
                Ok(())
            })();
            match result {
                Ok(()) => completed += 1,
                Err(error) => task.warn(Cat::Export, format!("{}: {error:#}", record.name)),
            }
        }
        Ok(completed)
    }
}

pub fn create(game: &NvlUnityGame, task: &Task) -> Result<Arc<dyn Gallery>> {
    Ok(Arc::new(NvlGallery::build(game, task)?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_names_and_unknowns_all_have_a_shelf() {
        assert_eq!(classify("Tiny Snow", "scfigrong_a_nol_024").0, Shelf::Sprite);
        assert_eq!(classify("Tiny Snow", "cbcg01a_073").0, Shelf::Cg);
        assert_eq!(classify("Tiny Snow", "cbcg01a_000_thum_over").0, Shelf::Other);
        assert_eq!(classify("Tiny Snow", "scbackground09f").1, "backgrounds");
        assert_eq!(classify("Epiphyllum in Love", "figyin_a").0, Shelf::Sprite);
        assert_eq!(classify("Epiphyllum in Love", "thcg12").0, Shelf::Cg);
        assert_eq!(classify("Dream Ending", "mmfig_a_01").0, Shelf::Sprite);
        assert_eq!(classify("Dream Ending", "figabig_01").0, Shelf::Sprite);
        assert_eq!(classify("Dream Ending", "mmcg12").0, Shelf::Cg);
        assert_eq!(classify("Dream Ending", "background01").1, "backgrounds");
        assert_eq!(classify("Dream Ending", "unknown_image").0, Shelf::Other);
    }
}
