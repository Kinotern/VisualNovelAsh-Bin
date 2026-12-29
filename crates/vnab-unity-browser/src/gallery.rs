//! Unity gallery: one Sprite entry per image, decoded only when displayed.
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
use crate::game::{Parsed, UnityGame, quick_name, sprite_frame};

pub struct Record {
    pub source: usize,
    pub index: usize,
    pub name: String,
    pub group: String,
    pub shelf: Shelf,
    pub class_id: i32,
}

pub struct Source {
    pub parsed: Arc<Parsed>,
    pub node: usize,
}

pub struct UnityGallery {
    pub sources: Vec<Source>,
    groups: Vec<GalleryGroup>,
    variants: HashMap<String, Vec<(String, String)>>,
    pub records: HashMap<String, Record>,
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

fn group_label(name: &str) -> String {
    if let Some(character) = name.strip_prefix("characters/").or_else(|| name.strip_prefix("cg/")) {
        return character.to_owned();
    }

    match name {
        "thumbnails" => tr!("鉴赏缩略图", "Gallery thumbnails").into(),
        "backgrounds" => tr!("背景", "Backgrounds").into(),
        "minigame_illustrations" => tr!("小游戏插图", "Minigame illustrations").into(),
        "credits" => tr!("片尾素材", "Credits").into(),
        "effects" => tr!("遮罩与效果", "Masks and effects").into(),
        "scene_overlays" => tr!("事件覆盖素材", "Event overlays").into(),
        "cg_unverified" => tr!("CG 部件与待核实素材", "CG parts and unverified assets").into(),
        "character_unverified" => tr!("角色目录的其他素材", "Other character-directory assets").into(),
        "skeleton_atlases" => tr!("骨骼图集", "Skeleton atlases").into(),
        "characters" => tr!("角色立绘", "Characters").into(),
        "ui" => tr!("界面素材", "UI assets").into(),
        "misc" => tr!("其他素材", "Other assets").into(),
        _ => name.to_owned(),
    }
}

impl UnityGallery {
    pub fn build(game: &UnityGame, task: &Task) -> Result<Self> {
        let (title, dir) = (game.adapter.resource_dir)(game.root()).context("未找到该游戏的 Unity 资源目录")?;
        Self::build_classified(game, task, |parsed, _node, _index, name, class_id| Ok((game.adapter.classify)(title, &dir, &parsed.path, name, class_id)))
    }

    /// Game-specific classification can use exact object IDs and logical resource maps.
    /// The default builder and other adapters retain their existing classification policy.
    pub fn build_classified(
        game: &UnityGame, task: &Task, mut classify: impl FnMut(&Arc<Parsed>, usize, usize, &str, i32) -> Result<(Shelf, String)>,
    ) -> Result<Self> {
        let (title, _dir) = (game.adapter.resource_dir)(game.root()).context("未找到该游戏的 Unity 资源目录")?;
        let plain = game.adapter.include_textures;
        let paths = (game.adapter.gallery_paths)(game.root(), task)?;
        let mut sources = Vec::new();
        let mut stamp_parts = Vec::new();
        let mut buckets: BTreeMap<(u8, String), Vec<(String, String)>> = BTreeMap::new();
        let mut records = HashMap::new();
        let mut backgrounds = Vec::new();
        for path in paths {
            task.check()?;
            // Unity's editor-supplied shaders/default textures have a separate serialization version.
            // Keep them browsable as containers, outside a game's artwork gallery.
            if path.file_name().is_some_and(|n| n == "unity_builtin_extra" || n == "unity default resources") {
                continue;
            }

            let nodes = if crate::game::is_bundle(&path, game.adapter.crypto) {
                let bundle = Bundle::open(&path, game.adapter.crypto).with_context(|| path.display().to_string())?;
                ensure!(plain || bundle.profile_name == title, "resource profile mismatch");
                bundle
                    .nodes
                    .iter()
                    .enumerate()
                    .filter(|(_, n)| !n.name.ends_with(".resS") && !n.name.ends_with(".resource"))
                    .map(|(i, _)| i)
                    .collect::<Vec<_>>()
            } else {
                vec![0]
            };
            for node in nodes {
                task.check()?;
                let parsed = game.parsed(&path, node)?;
                let source = sources.len();
                for (index, obj) in parsed.ser.objects.iter().enumerate() {
                    task.check()?;
                    let class_id = parsed.ser.type_of(obj).map_or(-1, |ty| ty.class_id);
                    if class_id != unity::class_id::SPRITE && !(plain && class_id == unity::class_id::TEXTURE2D) {
                        continue;
                    }
                    let raw = parsed.ser.object_bytes(&parsed.data, obj)?;
                    let name = quick_name(raw).unwrap_or_else(|| format!("PathID {}", obj.path_id));
                    if plain && class_id == unity::class_id::TEXTURE2D {
                        let ty = parsed.ser.type_of(obj).context("texture type missing")?;
                        let tree =
                            ty.node.as_ref().or_else(|| unity::fallback_tree(&parsed.ser.unity_version, class_id)).context("texture type tree missing")?;
                        let value = unity::read_object(tree, raw)?;
                        if value.get("m_Width").and_then(unity::Value::as_i64) == Some(0) || value.get("m_Height").and_then(unity::Value::as_i64) == Some(0) {
                            task.warn(Cat::Read, format!("{} / {name}: zero-size Texture2D placeholder", path.display()));
                            continue;
                        }
                    }

                    let (shelf, group_name) = classify(&parsed, node, index, &name, class_id)?;
                    let group = format!("{}:{group_name}", shelf_dir(shelf));
                    let key = format!("sprite:{source}:{index}");
                    buckets.entry((shelf_id(shelf), group_name.clone())).or_default().push((key.clone(), name.clone()));
                    if group_name == "backgrounds" {
                        backgrounds.push((key.clone(), name.clone()));
                    }
                    records.insert(key, Record { source, index, name, group, shelf, class_id });
                }
                sources.push(Source { parsed, node });
            }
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
        ensure!(!records.is_empty(), "Unity 图片资源中没有 Sprite 对象");
        let stamp = format!("{}-gallery-v6:{}", game.adapter.engine.id(), stamp_parts.join("|"));
        Ok(Self { sources, groups, variants, records, backgrounds, stamp })
    }

    pub fn composition_frame(&self, key: &str, task: &Task) -> Result<Frame> {
        let record = self.records.get(key).context("composition asset missing")?;
        if record.class_id == unity::class_id::SPRITE {
            let source = &self.sources[record.source];
            crate::game::sprite_frame_full(&source.parsed, source.node, &self.value(record)?)
        } else {
            self.frame(key, task)
        }
    }
    /// A custom material samples Sprite.texture, not a reconstructed Sprite
    /// canvas. Keep its actual filter/wrap state, and reject packed UV layouts
    /// until that material's atlas coordinates have been recovered.
    pub fn composition_texture(&self, key: &str, task: &Task) -> Result<vnab_core::scene::Texture> {
        self.material_texture(key, true, task)
    }
    /// im.Crop operates on Sprite.texture in texture pixels, independently of
    /// that Sprite's packed UV rectangle.
    pub fn composition_raw_texture(&self, key: &str, task: &Task) -> Result<vnab_core::scene::Texture> {
        self.material_texture(key, false, task)
    }
    fn material_texture(&self, key: &str, require_full_rect: bool, task: &Task) -> Result<vnab_core::scene::Texture> {
        use vnab_core::scene::{Sampling, Texture, Wrap};
        task.check()?;
        let record = self.records.get(key).context("shader sprite missing")?;
        let source = &self.sources[record.source];
        let sprite = self.value(record)?;
        let ptr = sprite.get("m_RD").and_then(|v| v.get("texture")).context("shader sprite has no direct texture")?;
        let external = source.parsed.external(ptr)?;
        let (parsed, node) = external.as_ref().map_or((source.parsed.as_ref(), source.node), |(p, n)| (p.as_ref(), *n));
        let id = ptr.get("m_PathID").and_then(unity::Value::as_i64).context("shader texture ID missing")?;
        let object = parsed.ser.objects.iter().find(|o| o.path_id == id).context("shader texture object missing")?;
        let ty = parsed.ser.type_of(object).context("shader texture type missing")?;
        let tree = ty.node.as_ref().or_else(|| unity::fallback_tree(&parsed.ser.unity_version, ty.class_id)).context("shader texture schema missing")?;
        let value = unity::read_object(tree, parsed.ser.object_bytes(&parsed.data, object)?)?;
        let tex = crate::game::texture_from_value(parsed, node, &value)?;
        let rect = sprite.get("m_RD").and_then(|v| v.get("textureRect")).context("shader sprite UV rect missing")?;
        let number = |field: &str| rect.get(field).and_then(unity::Value::as_i64).unwrap_or(-1);
        ensure!(
            !require_full_rect
                || (number("x") == 0 && number("y") == 0 && number("width") == i64::from(tex.width) && number("height") == i64::from(tex.height)),
            "custom material Sprite uses packed atlas UVs; exact mapping required"
        );
        let settings = value.get("m_TextureSettings").context("shader sampler settings missing")?;
        let wrap = |field| -> Result<Wrap> {
            Ok(match settings.get(field).and_then(unity::Value::as_i64).context("shader sampler wrap missing")? {
                0 => Wrap::Repeat,
                1 => Wrap::Clamp,
                2 => Wrap::Mirror,
                3 => Wrap::MirrorOnce,
                n => anyhow::bail!("unknown texture wrap {n}"),
            })
        };
        let linear = settings.get("m_FilterMode").and_then(unity::Value::as_i64).context("texture filter missing")? != 0;
        Ok(Texture {
            frame: Frame { width: tex.width, height: tex.height, channels: 4, pixels: unity::decode_rgba(&tex)?, delay_ms: 0 },
            sampling: Sampling { linear, wrap: [wrap("m_WrapU")?, wrap("m_WrapV")?] },
        })
    }
    pub fn value(&self, record: &Record) -> Result<unity::Value> {
        let parsed = &self.sources.get(record.source).context("Sprite 资源来源索引越界")?.parsed;
        let obj = parsed.ser.objects.get(record.index).context("Sprite 对象索引越界")?;
        let ty = parsed.ser.type_of(obj).context("Sprite 类型缺失")?;
        if ty.class_id == unity::class_id::SPRITE && ty.node.is_none() && parsed.ser.unity_version == "2018.4.19f1" {
            return crate::sprite2018::parse(parsed.ser.object_bytes(&parsed.data, obj)?);
        }
        let tree = ty.node.as_ref().or_else(|| unity::fallback_tree(&parsed.ser.unity_version, ty.class_id)).context("Unity image type tree missing")?;
        unity::read_object(tree, parsed.ser.object_bytes(&parsed.data, obj)?)
    }

    fn frame(&self, key: &str, task: &Task) -> Result<Frame> {
        task.check()?;
        let record = self.records.get(key).context("图库中没有此 Sprite")?;
        let source = self.sources.get(record.source).context("Sprite 资源来源索引越界")?;
        let value = self.value(record)?;
        if record.class_id == unity::class_id::TEXTURE2D {
            let tex = crate::game::texture_from_value(&source.parsed, source.node, &value)?;
            let pixels = unity::decode_rgba(&tex)?;
            Ok(Frame { width: tex.width, height: tex.height, channels: 4, pixels, delay_ms: 0 })
        } else {
            sprite_frame(&source.parsed, source.node, &value)
        }
    }
}

impl Gallery for UnityGallery {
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
        let (width, height) = if record.class_id == unity::class_id::TEXTURE2D {
            (value.get("m_Width")?.as_u64()? as u32, value.get("m_Height")?.as_u64()? as u32)
        } else {
            let rect = value.get("m_Rect")?;
            (rect.get("width")?.as_u64()? as u32, rect.get("height")?.as_u64()? as u32)
        };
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

pub fn create(game: &UnityGame, task: &Task) -> Result<Arc<dyn Gallery>> {
    Ok(Arc::new(UnityGallery::build(game, task)?))
}
