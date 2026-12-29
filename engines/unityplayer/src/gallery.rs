//! Metadata-only gallery discovery; pixels are decoded on demand with a bounded cache.
use crate::{
    avatar::{self, Avatar},
    catalog::Catalog,
    dicing,
};
use anyhow::{Context, Result, ensure};
use rayon::prelude::*;
use std::{
    collections::{BTreeMap, HashMap, VecDeque},
    hash::{Hash, Hasher},
    path::Path,
    sync::{Arc, Mutex},
    time::Instant,
};
use vnab_core::{
    Task,
    browse::Frame,
    engine::{Facet, Gallery, GalleryGroup, GalleryInfo, GalleryItem, GalleryLayer, Game, Shelf},
    log::Cat,
};
use vnab_unity::{self as unity, Value};
use vnab_unity_browser::{
    bundle::Bundle,
    game::{UnityGame, quick_name, sprite_frame_full, texture_from_value},
    metadata::SourceMetadata,
};

const MAX_CACHE: usize = 64 * 1024 * 1024;
#[derive(Default, Debug)]
pub struct Stats {
    pub files: usize,
    pub skipped: usize,
    pub metadata_bytes: usize,
    pub retained_metadata_bytes: usize,
    pub object_bytes: usize,
    pub errors: usize,
    pub retained_prefetch_bytes: usize,
    pub seconds: f64,
}
enum Picture {
    Object { index: usize, class: i32 },
    Loose(std::path::PathBuf),
    Dicing { spec: Arc<dicing::Spec>, image: usize },
    Avatar { avatar: Arc<Avatar>, defaults: Vec<Option<usize>> },
}
struct Image {
    source: Option<usize>,
    name: String,
    group: String,
    shelf: Shelf,
    size: (u32, u32),
    picture: Picture,
}
struct Cached {
    source: usize,
    index: usize,
    frame: Arc<Frame>,
}
#[derive(Default)]
struct PixelCache {
    items: VecDeque<Cached>,
    bytes: usize,
}
pub struct LazyGallery {
    game: UnityGame,
    sources: Vec<SourceMetadata>,
    images: Vec<Image>,
    groups: Vec<GalleryGroup>,
    variants: HashMap<String, Vec<(String, String)>>,
    cache: Mutex<PixelCache>,
    stamp: String,
    #[cfg(test)]
    pub stats: Stats,
}
struct Pending {
    source: usize,
    name: String,
    size: (u32, u32),
    picture: Picture,
    raw: bool,
}
fn id(n: usize) -> String {
    format!("image:{n}")
}
fn shelf_name(s: Shelf) -> &'static str {
    match s {
        Shelf::Sprite => "sprite",
        Shelf::Cg => "cg",
        Shelf::Other => "other",
    }
}
fn value(meta: &SourceMetadata, index: usize) -> Result<Value> {
    let obj = meta.ser.objects.get(index).context("object index")?;
    let ty = meta.ser.type_of(obj).context("object type")?;
    let tree = ty.node.as_ref().or_else(|| unity::fallback_tree(&meta.ser.unity_version, ty.class_id)).context("object type tree missing")?;
    unity::read_object(tree, &meta.object_bytes(index, 8 * 1024 * 1024)?)
}
fn image_size(meta: &SourceMetadata, index: usize, class: i32) -> Result<(u32, u32)> {
    let obj = &meta.ser.objects[index];
    let ty = meta.ser.type_of(obj).context("image type")?;
    let tree = ty.node.as_ref().or_else(|| unity::fallback_tree(&meta.ser.unity_version, class)).context("image type tree missing")?;
    let mut prefix = tree.clone();
    let end = prefix.children.iter().position(|c| c.name == if class == 28 { "m_Height" } else { "m_Rect" }).context("image dimensions missing")?;
    prefix.children.truncate(end + 1);
    let v = unity::read_object(&prefix, &meta.object_prefix(index, 4096)?)?;
    if class == 28 {
        Ok((v.get("m_Width").and_then(Value::as_u64).context("width")? as u32, v.get("m_Height").and_then(Value::as_u64).context("height")? as u32))
    } else {
        let rect = v.get("m_Rect").context("Sprite rect")?;
        Ok((avatar::dimension(rect.get("width").context("width")?)?, avatar::dimension(rect.get("height").context("height")?)?))
    }
}
/// Unity's own build manifest can prove that a bundle contains only AudioClip.
/// Missing/mixed/unknown manifests never exclude a bundle from image discovery.
fn audio_only_manifest(path: &Path) -> bool {
    let mut name = path.as_os_str().to_os_string();
    name.push(".manifest");
    let manifest = std::path::PathBuf::from(name);
    let Ok(meta) = std::fs::metadata(&manifest) else { return false };
    if meta.len() > 64 * 1024 {
        return false;
    }
    let Ok(text) = std::fs::read_to_string(manifest) else { return false };
    audio_only_text(&text)
}
fn audio_only_text(text: &str) -> bool {
    let Some((_, classes)) = text.split_once("\nClassTypes:") else { return false };
    let Some((classes, rest)) = classes.split_once("SerializeReferenceClassIdentifiers:") else { return false };
    let ids: Vec<_> = classes.lines().filter_map(|line| line.trim().strip_prefix("- Class:")).map(str::trim).collect();
    if ids.is_empty() || ids.iter().any(|&id| id != "83") {
        return false;
    }
    let Some((_, assets)) = rest.split_once("\nAssets:") else { return false };
    let Some((assets, _)) = assets.split_once("\nDependencies:") else { return false };
    let assets: Vec<_> = assets.lines().filter_map(|l| l.trim().strip_prefix("- ")).collect();
    !assets.is_empty()
        && assets.iter().all(|name| {
            let ext = Path::new(name).extension().unwrap_or_default().to_string_lossy().to_ascii_lowercase();
            matches!(ext.as_str(), "ogg" | "wav" | "mp3" | "aif" | "aiff" | "flac")
        })
}

impl LazyGallery {
    pub fn build(game: &UnityGame, task: &Task) -> Result<Self> {
        let start = Instant::now();
        let root = game.root();
        let mut stats = Stats::default();
        task.stage(tr!("扫描资源目录", "Scanning resource folders"), 0);
        let paths = (game.adapter.gallery_paths)(root, task)?;
        task.stage(tr!("整理图片目录", "Indexing images"), paths.len() as u64);
        let mut sources = Vec::new();
        let mut pending = Vec::new();
        let mut catalog = Catalog::default();
        let mut stamp = std::collections::hash_map::DefaultHasher::new();
        let pool = rayon::ThreadPoolBuilder::new().num_threads(std::thread::available_parallelism().map_or(2, |n| n.get()).min(4)).build()?;
        let batches: Vec<Result<_>> = pool.install(|| {
            paths
                .par_iter()
                .map(|path| {
                    let mut stats = Stats::default();
                    let mut sources = Vec::new();
                    let mut pending = Vec::new();
                    let mut catalog = Catalog::default();
                    task.check()?;
                    stats.files += 1;
                    task.detail(path.strip_prefix(root).unwrap_or(path).display().to_string());
                    let result = (|| -> Result<()> {
                        if path.file_name().is_some_and(|n| n == "unity_builtin_extra" || n == "unity default resources") {
                            return Ok(());
                        }
                        if audio_only_manifest(path) {
                            stats.skipped += 1;
                            return Ok(());
                        }
                        let nodes = if vnab_unity_browser::game::is_bundle(path, game.adapter.crypto) {
                            let bundle = Bundle::open(path, game.adapter.crypto)?;
                            bundle
                                .nodes
                                .iter()
                                .enumerate()
                                .filter(|(_, n)| !n.name.to_ascii_lowercase().ends_with(".ress") && !n.name.to_ascii_lowercase().ends_with(".resource"))
                                .map(|(i, _)| i)
                                .collect::<Vec<_>>()
                        } else {
                            vec![0]
                        };
                        for node in nodes {
                            task.check()?;
                            let meta = SourceMetadata::open_gallery(path, node, game.adapter.crypto, task)?;
                            stats.metadata_bytes += meta.metadata_bytes;
                            meta.prefetch_small_objects(512 * 1024)?;
                            catalog.feed(&meta, task)?;
                            if !meta.ser.objects.iter().any(|o| meta.ser.type_of(o).is_some_and(|t| matches!(t.class_id, 28 | 213))) {
                                stats.skipped += 1;
                                continue;
                            }
                            let source = sources.len();
                            let mut node_pending = Vec::new();
                            let mut domain = false;
                            for (index, obj) in meta.ser.objects.iter().enumerate() {
                                let Some(ty) = meta.ser.type_of(obj) else { continue };
                                if ty.class_id != 114 {
                                    continue;
                                }
                                let Some(tree) = &ty.node else { continue };
                                if tree.children.iter().any(|c| c.name == "textureDataList") {
                                    let v = value(&meta, index)?;
                                    let spec = Arc::new(dicing::parse(&v)?);
                                    for (image, s) in spec.images.iter().enumerate() {
                                        node_pending.push(Pending {
                                            source,
                                            name: s.name.clone(),
                                            size: (s.width, s.height),
                                            picture: Picture::Dicing { spec: spec.clone(), image },
                                            raw: false,
                                        });
                                    }
                                    domain = true;
                                } else if tree.children.iter().any(|c| c.name == "categories") && tree.children.iter().any(|c| c.name == "optionTag") {
                                    let avatar = Arc::new(Avatar::parse(&value(&meta, index)?, &meta)?);
                                    node_pending.push(Pending {
                                        source,
                                        name: avatar.name.clone(),
                                        size: avatar.size,
                                        picture: Picture::Avatar { defaults: avatar.defaults(None), avatar },
                                        raw: false,
                                    });
                                    domain = true;
                                }
                            }
                            let sprites = meta.ser.objects.iter().any(|o| meta.ser.type_of(o).is_some_and(|t| t.class_id == 213));
                            for (index, obj) in meta.ser.objects.iter().enumerate() {
                                task.check()?;
                                let class = meta.ser.type_of(obj).map_or(-1, |t| t.class_id);
                                if !matches!(class, 28 | 213) {
                                    continue;
                                }
                                // Atlas pages remain available as raw material; complete Avatar/Dicing views are separate.
                                if !domain && sprites && class == 28 {
                                    continue;
                                }
                                let name = quick_name(&meta.object_prefix(index, 512)?).unwrap_or_else(|| format!("PathID {}", obj.path_id));
                                let size = image_size(&meta, index, class)?;
                                if size.0 == 0 || size.1 == 0 {
                                    continue;
                                }
                                node_pending.push(Pending { source, name, size, picture: Picture::Object { index, class }, raw: domain });
                            }
                            stats.object_bytes += meta.object_bytes_read() as usize;
                            stats.retained_metadata_bytes += meta.metadata_bytes;
                            pending.extend(node_pending);
                            meta.clear_prefetch();
                            sources.push(meta);
                        }
                        Ok(())
                    })();
                    if let Err(e) = result {
                        if vnab_core::task::is_cancelled(&e) {
                            return Err(e);
                        }
                        stats.errors += 1;
                        task.warn(Cat::Read, format!("{}: {e:#}", path.display()));
                    }
                    task.advance(1);
                    Ok((stats, sources, pending, catalog))
                })
                .collect()
        });
        for (path, batch) in paths.iter().zip(batches) {
            path.hash(&mut stamp);
            if let Ok(m) = std::fs::metadata(path) {
                m.len().hash(&mut stamp);
                m.modified().ok().hash(&mut stamp);
            }
            let (batch, mut source_batch, pending_batch, classification) = batch?;
            let base = sources.len();
            pending.extend(pending_batch.into_iter().map(|mut p| {
                p.source += base;
                p
            }));
            sources.append(&mut source_batch);
            catalog.merge(classification);
            stats.files += batch.files;
            stats.skipped += batch.skipped;
            stats.metadata_bytes += batch.metadata_bytes;
            stats.retained_metadata_bytes += batch.retained_metadata_bytes;
            stats.object_bytes += batch.object_bytes;
            stats.errors += batch.errors;
        }
        catalog.finish();
        let catboys = super::data_dir(root)?.filter(|d| super::catboys::applies(d));
        let role_sources = if catboys.is_some() {
            catalog
                .graphics
                .values()
                .flatten()
                .filter(|g| g.format == "Dicing")
                .map(|g| crate::catalog::key(&g.file))
                .collect::<std::collections::HashSet<_>>()
                .len()
        } else {
            catalog.stand_files.len()
        };
        task.info(
            Cat::Read,
            format!(
                "图库配置：{} 处配置，{} 项 CG 资源、{} 项角色资源、{} 项背景资源声明",
                catalog.config_sources.len(),
                catalog.cg_files.len(),
                role_sources,
                catalog.bg_files.len()
            ),
        );
        let mut images = Vec::new();
        let mut variants = HashMap::<String, Vec<(String, String)>>::new();
        let mut buckets = BTreeMap::<(u8, String), Vec<GalleryItem>>::new();
        for p in pending {
            let meta = &sources[p.source];
            let physical = meta.path.file_stem().unwrap_or_default().to_string_lossy();
            let choices: Vec<String> = if let Picture::Avatar { avatar, .. } = &p.picture {
                avatar.categories.iter().flat_map(|c| c.choices.iter().map(|x| x.name.clone())).collect()
            } else {
                vec![p.name.clone()]
            };
            let (mut shelf, mut kind) = catalog.role(&physical, choices.into_iter());
            let mut picture = p.picture;
            let mut label = p.name;
            let mut label_file = physical.into_owned();
            if catboys.is_some() {
                if meta.path.parent().is_some_and(|p| p.ends_with("texture/thumbnail/cg")) {
                    shelf = Shelf::Other;
                    kind = "CG 缩略图".into();
                } else if let Picture::Dicing { .. } = picture {
                    if let Some(pose) = catalog.dicing_pose(&label_file, &label) {
                        shelf = Shelf::Sprite;
                        kind = "角色立绘".into();
                        // Prefer the unique non-placeholder owner when a
                        // late table row is explicitly named “？？？”.
                        let actor = catalog.dicing_actor(&label_file).unwrap_or(&pose.actor);
                        label_file = format!("{} · {label_file}", actor);
                        label = format!("{} · {label}", pose.pattern);
                    } else if let Some(actor) = catalog.dicing_actor(&label_file) {
                        // Some Utage tables omit CharacterName for one late
                        // row. Keep its raw image name, but attach it to the
                        // uniquely proven actor instead of leaking it into
                        // the generic “unknown” shelf.
                        shelf = Shelf::Sprite;
                        kind = "角色立绘".into();
                        label_file = format!("{} · {label_file}", actor);
                    }
                }
            }
            if let Picture::Avatar { avatar, defaults } = &mut picture {
                let patterns = catalog.patterns(&label_file);
                if let Some(g) = patterns.iter().find(|g| avatar.defaults(Some(g)).iter().any(Option::is_some)) {
                    *defaults = avatar.defaults(Some(g));
                }
            }
            if p.raw {
                shelf = Shelf::Other;
                kind = if kind == "事件 CG" {
                    "CG 原始素材".into()
                } else if kind == "角色立绘" {
                    "立绘原始素材".into()
                } else {
                    "图集与部件".into()
                };
            }
            let group = format!("{}:{}:{}", shelf_name(shelf), kind, label_file);
            let key = id(images.len());
            variants.entry(group.clone()).or_default().push((key, label.clone()));
            images.push(Image { source: Some(p.source), name: label, group, shelf, size: p.size, picture });
        }
        if let Some(data) = catboys {
            for img in super::catboys::images(&data, &catalog, task)? {
                img.path.hash(&mut stamp);
                if let Ok(m) = std::fs::metadata(&img.path) {
                    m.len().hash(&mut stamp);
                    m.modified().ok().hash(&mut stamp);
                }
                let kind = if img.shelf == Shelf::Cg { "事件 CG" } else { "背景" };
                let group = format!("{}:{kind}:{}", shelf_name(img.shelf), img.group);
                variants.entry(group.clone()).or_default().push((id(images.len()), img.name.clone()));
                images.push(Image { source: None, name: img.name, group, shelf: img.shelf, size: img.size, picture: Picture::Loose(img.path) });
            }
        }
        for (group, members) in &variants {
            let first = &images[parse_id(&members[0].0)?];
            let (_, rest) = group.split_once(':').context("group")?;
            let (kind, physical) = rest.split_once(':').context("group")?;
            let shelf = match first.shelf {
                Shelf::Sprite => 0,
                Shelf::Cg => 1,
                Shelf::Other => 2,
            };
            buckets.entry((shelf, kind.into())).or_default().push(GalleryItem::new(group, physical, Some(members.len())));
        }
        let mut groups = Vec::new();
        for ((shelf, name), mut items) in buckets {
            items.sort_by(|a, b| a.label.cmp(&b.label));
            groups.push(GalleryGroup { name, shelf: Shelf::ALL[shelf as usize], items });
        }
        stats.retained_prefetch_bytes = sources.iter().map(SourceMetadata::prefetched_bytes).sum();
        stats.seconds = start.elapsed().as_secs_f64();
        ensure!(!images.is_empty(), "没有找到可查看的图片；请查看资源读取日志");
        task.info(
            Cat::Read,
            format!(
                "图库：{} 文件，{} 个无图源已跳过，{} 个图片源，{} 项视图；索引 {:.2} MiB，{:.2} 秒，{} 项异常",
                stats.files,
                stats.skipped,
                sources.len(),
                images.len(),
                stats.retained_metadata_bytes as f64 / 1048576.,
                stats.seconds,
                stats.errors
            ),
        );
        let stamp = format!("unity-lazy-gallery-v2:{:016x}", stamp.finish());
        Ok(Self {
            game: UnityGame::new(root, game.adapter),
            sources,
            images,
            groups,
            variants,
            cache: Mutex::new(PixelCache::default()),
            stamp,
            #[cfg(test)]
            stats,
        })
    }
    fn pixels(&self, source: usize, index: usize, task: &Task) -> Result<Arc<Frame>> {
        task.check()?;
        {
            let mut cache = self.cache.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(i) = cache.items.iter().position(|c| c.source == source && c.index == index) {
                let item = cache.items.remove(i).context("frame cache")?;
                let frame = item.frame.clone();
                cache.items.push_back(item);
                return Ok(frame);
            }
        }
        let meta = &self.sources[source];
        let parsed = self.game.parsed(&meta.path, meta.node)?;
        let obj = parsed.ser.objects.get(index).context("image object")?;
        let ty = parsed.ser.type_of(obj).context("image type")?;
        let tree = ty.node.as_ref().or_else(|| unity::fallback_tree(&parsed.ser.unity_version, ty.class_id)).context("image schema missing")?;
        let v = unity::read_object(tree, parsed.ser.object_bytes(&parsed.data, obj)?)?;
        let frame = if ty.class_id == 213 {
            sprite_frame_full(&parsed, meta.node, &v)?
        } else {
            let tex = texture_from_value(&parsed, meta.node, &v)?;
            Frame { width: tex.width, height: tex.height, channels: 4, pixels: unity::decode_rgba(&tex)?, delay_ms: 0 }
        };
        frame.check()?;
        let frame = Arc::new(frame);
        let mut cache = self.cache.lock().unwrap_or_else(|e| e.into_inner());
        if frame.pixels.len() <= MAX_CACHE {
            while cache.bytes + frame.pixels.len() > MAX_CACHE || cache.items.len() >= 16 {
                let Some(old) = cache.items.pop_front() else { break };
                cache.bytes -= old.frame.pixels.len();
            }
            cache.bytes += frame.pixels.len();
            cache.items.push_back(Cached { source, index, frame: frame.clone() });
        }
        Ok(frame)
    }
    fn pointer_pixels(&self, source: usize, reference: dicing::Pointer, task: &Task) -> Result<Arc<Frame>> {
        ensure!(reference.file_id == 0, "图样引用了外部文件，需明确依赖映射");
        let meta = &self.sources[source];
        let index = meta.ser.objects.iter().position(|o| o.path_id == reference.path_id).context("declared image missing")?;
        self.pixels(source, index, task)
    }
    fn frame(&self, key: &str, task: &Task) -> Result<Frame> {
        let (base, selection) = key.split_once('@').map_or((key, None), |(a, b)| (a, Some(b)));
        let record = self.images.get(parse_id(base)?).context("image index out of bounds")?;
        let source = || record.source.context("serialized image source missing");
        match &record.picture {
            Picture::Loose(path) => super::catboys::frame(path, record.size),
            Picture::Object { index, .. } => Ok((*self.pixels(source()?, *index, task)?).clone()),
            Picture::Dicing { spec, image } => {
                let image_spec = &spec.images[*image];
                let source = source()?;
                let meta = &self.sources[source];
                let mut atlases = Vec::new();
                for &reference in &spec.atlas_textures {
                    ensure!(reference.file_id == 0, "Dicing external atlas unsupported");
                    let Some(index) = meta.ser.objects.iter().position(|o| o.path_id == reference.path_id) else { continue };
                    let name = quick_name(&meta.object_prefix(index, 512)?).unwrap_or_default();
                    if name != image_spec.atlas_name {
                        continue;
                    }
                    atlases.push((reference, name, self.pixels(source, index, task)?));
                    break;
                }
                let borrowed: Vec<_> = atlases.iter().map(|(pointer, name, frame)| dicing::Atlas { pointer: *pointer, name, frame }).collect();
                dicing::reconstruct_task(spec, *image, &borrowed, true, task)
            }
            Picture::Avatar { avatar, defaults } => {
                let selected = if let Some(s) = selection {
                    s.split(',').map(|v| if v == "n" { Ok(None) } else { v.parse::<usize>().map(Some) }).collect::<std::result::Result<Vec<_>, _>>()?
                } else {
                    defaults.clone()
                };
                let source = source()?;
                avatar.compose(&selected, |reference| self.pointer_pixels(source, reference, task))
            }
        }
    }
    fn record(&self, key: &str) -> Option<&Image> {
        self.images.get(parse_id(key.split('@').next()?).ok()?)
    }
}
fn parse_id(s: &str) -> Result<usize> {
    s.strip_prefix("image:").context("image key")?.parse().context("image index")
}
impl Gallery for LazyGallery {
    fn index(&self) -> Vec<GalleryGroup> {
        self.groups.clone()
    }
    fn stamp(&self) -> Option<String> {
        Some(self.stamp.clone())
    }
    fn variants(&self, item: &str) -> Vec<(String, String)> {
        self.variants.get(item).cloned().unwrap_or_default()
    }
    fn variants_with(&self, item: &str, facets: &BTreeMap<String, String>) -> Vec<(String, String)> {
        self.variants(item)
            .into_iter()
            .map(|(key, label)| {
                if let Some(Image { picture: Picture::Avatar { avatar, defaults }, .. }) = self.record(&key) {
                    let choices = avatar.selected(defaults, facets).into_iter().map(|v| v.map_or("n".into(), |n| n.to_string())).collect::<Vec<_>>().join(",");
                    (format!("{key}@{choices}"), label)
                } else {
                    (key, label)
                }
            })
            .collect()
    }
    fn facets(&self, item: &str) -> Vec<Facet> {
        let Some((key, _)) = self.variants.get(item).and_then(|v| v.first()) else { return vec![] };
        let Some(Image { picture: Picture::Avatar { avatar, defaults }, .. }) = self.record(key) else { return vec![] };
        avatar
            .categories
            .iter()
            .enumerate()
            .map(|(i, c)| {
                let mut values = Vec::new();
                if let Some(Some(default)) = defaults.get(i)
                    && let Some(choice) = c.choices.get(*default)
                {
                    values.push((default.to_string(), choice.name.clone()));
                }
                values.push(("none".into(), tr!("无", "None").into()));
                values.extend(
                    c.choices.iter().enumerate().filter(|(j, _)| defaults.get(i).copied().flatten() != Some(*j)).map(|(j, p)| (j.to_string(), p.name.clone())),
                );
                (format!("tag_{i}"), c.name.clone(), values)
            })
            .collect()
    }
    fn render(&self, item: &str, variant: &str, task: &Task) -> Result<Vec<Frame>> {
        let record = self.record(variant).context("image not found")?;
        ensure!(record.group == item, "image belongs to another group");
        Ok(vec![self.frame(variant, task)?])
    }
    fn thumb(&self, item: &str, variant: &str, max: u32) -> Result<Option<Frame>> {
        let mut frame = self.render(item, variant, &Task::silent())?.remove(0);
        let image = image::RgbaImage::from_raw(frame.width, frame.height, std::mem::take(&mut frame.pixels)).context("RGBA frame")?;
        let image = image::DynamicImage::ImageRgba8(image).thumbnail(max.max(1), max.max(1)).to_rgba8();
        Ok(Some(Frame { width: image.width(), height: image.height(), channels: 4, pixels: image.into_raw(), delay_ms: 0 }))
    }
    fn backgrounds(&self) -> Vec<(String, String)> {
        self.images.iter().enumerate().filter(|(_, r)| r.group.contains(":背景:")).map(|(i, r)| (id(i), r.name.clone())).collect()
    }
    fn background(&self, key: &str) -> Result<Option<Frame>> {
        Ok(Some(self.frame(key, &Task::silent())?))
    }
    fn info(&self, item: &str, variant: &str) -> Option<GalleryInfo> {
        let r = self.record(variant)?;
        if r.group != item {
            return None;
        }
        let (path, note) = if let Picture::Loose(path) = &r.picture {
            (path, "JPEG · StreamingAssets".to_string())
        } else {
            let source = self.sources.get(r.source?)?;
            (&source.path, format!("SerializedFile 节点 {}", source.node))
        };
        Some(GalleryInfo {
            group: r.name.clone(),
            kind: match r.picture {
                Picture::Dicing { .. } => "Utage Dicing",
                Picture::Avatar { .. } => "Utage Avatar",
                Picture::Object { class: 213, .. } => "Unity Sprite",
                Picture::Loose(_) => "JPEG",
                _ => "Texture2D",
            }
            .into(),
            canvas: r.size,
            frames: 1,
            layers: vec![GalleryLayer { name: r.name.clone(), offset: (0, 0), size: r.size, label: r.name.clone(), note, source: path.display().to_string() }],
            problem: None,
        })
    }
    fn export(&self, items: &[(String, String)], out: &Path, task: &Task) -> Result<usize> {
        let mut count = 0;
        for (item, variant) in items {
            task.check()?;
            let Some(record) = self.record(variant) else { continue };
            if record.group != *item {
                continue;
            }
            let frame = self.frame(variant, task)?;
            let folder = out.join(shelf_name(record.shelf));
            std::fs::create_dir_all(&folder)?;
            let safe: String = record.name.chars().map(|c| if c.is_control() || "<>:\"/\\|?*".contains(c) { '_' } else { c }).collect();
            let file = std::fs::File::create(folder.join(format!("{safe}_{}.png", parse_id(variant.split('@').next().context("variant")?)?)))?;
            let mut encoder = png::Encoder::new(std::io::BufWriter::new(file), frame.width, frame.height);
            encoder.set_color(png::ColorType::Rgba);
            encoder.set_depth(png::BitDepth::Eight);
            encoder.write_header()?.write_image_data(&frame.pixels)?;
            count += 1;
        }
        Ok(count)
    }
}
pub fn create(game: &UnityGame, task: &Task) -> Result<Arc<dyn Gallery>> {
    Ok(Arc::new(LazyGallery::build(game, task)?))
}

#[cfg(test)]
mod discovery_tests {
    use super::*;
    #[test]
    fn only_complete_audio_type_manifests_skip_bundle_parsing() {
        let audio = "ManifestFileVersion: 0\nClassTypes:\n- Class: 83\n  Script: {instanceID: 0}\nSerializeReferenceClassIdentifiers: []\nAssets:\n- Assets/Sound/voice.ogg\nDependencies: []\n";
        assert!(audio_only_text(audio));
        assert!(!audio_only_text(&audio.replace("- Class: 83", "- Class: 83\n- Class: 28")));
        assert!(!audio_only_text(&audio.replace("voice.ogg", "face.png")));
        assert!(!audio_only_text(&audio.replace("Dependencies:", "Unknown:")));
        assert!(!audio_only_text(""));
    }
}
