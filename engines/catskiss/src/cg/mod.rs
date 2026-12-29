mod binary;
mod book;
mod expr;
mod game_tables;
mod graph;
mod odin;
mod raster;
mod registrations;
mod rules;
mod runtime;
use anyhow::{Context, Result, ensure};
use graph::{Definition, Graph, mul};
use raster::{Blend, Draw};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    path::Path,
    sync::{Arc, Mutex},
};
use vnab_core::{
    Task,
    browse::{Frame, LayerInfo, LayerSource, LayerVariant, Layered},
    engine::{Gallery, GalleryGroup, GalleryInfo, GalleryItem, GalleryLayer, GalleryMedia, Shelf},
};
use vnab_unity as unity;
use vnab_unity_browser::{
    gallery::UnityGallery,
    game::{Parsed, UnityGame},
};
// Output disambiguation only; source identities remain file/node/PathID.
fn runtime_export_name(item: &str, variant: &str) -> String {
    use std::hash::{Hash, Hasher};
    let mut tag = std::hash::DefaultHasher::new();
    variant.hash(&mut tag);
    format!("{}_{:016x}_initial.png", item.replace(':', "_"), tag.finish())
}
const SIZE: [u32; 2] = [1920, 1080];
fn path_key(p: &Path) -> String {
    p.to_string_lossy().replace('\\', "/").to_lowercase()
}
fn number(v: &unity::Value) -> Result<f32> {
    match v {
        unity::Value::Float(x) => Ok(*x),
        unity::Value::Double(x) => Ok(*x as f32),
        _ => anyhow::bail!("Sprite geometry is not a float"),
    }
}
fn field(v: &unity::Value, k: &str) -> Result<f32> {
    number(v.get(k).with_context(|| format!("Sprite field {k} missing"))?)
}
fn target(parsed: &Arc<Parsed>, node: usize, p: binary::Ptr) -> Result<(String, usize, i64)> {
    let value = unity::Value::Obj(vec![("m_FileID".into(), unity::Value::Int(p.file.into())), ("m_PathID".into(), unity::Value::Int(p.id))]);
    let ext = parsed.external(&value)?;
    let (src, n) = ext.as_ref().map_or((parsed, node), |(s, n)| (s, *n));
    Ok((path_key(&src.path), n, p.id))
}
#[derive(Default)]
struct Cache {
    frames: HashMap<String, (Arc<Frame>, u64)>,
    bytes: usize,
    tick: u64,
}
impl Cache {
    fn get(&mut self, k: &str) -> Option<Arc<Frame>> {
        self.tick += 1;
        let (f, t) = self.frames.get_mut(k)?;
        *t = self.tick;
        Some(f.clone())
    }
    fn insert(&mut self, k: String, f: Arc<Frame>) {
        let n = f.pixels.len();
        if n > 64 * 1024 * 1024 {
            return;
        }
        while self.bytes + n > 64 * 1024 * 1024 {
            let Some(key) = self.frames.iter().min_by_key(|(_, (_, t))| *t).map(|(k, _)| k.clone()) else { break };
            if let Some((old, _)) = self.frames.remove(&key) {
                self.bytes -= old.pixels.len();
            }
        }
        self.tick += 1;
        if let Some((old, _)) = self.frames.insert(k, (f, self.tick)) {
            self.bytes -= old.pixels.len();
        }
        self.bytes += n;
    }
}
struct Part {
    go: i64,
    draw: Draw,
    z: f32,
    order: i16,
    layer: i32,
}
struct Model {
    graph: Arc<Graph>,
    definition: Definition,
    label: String,
    origin: String,
    parts: Vec<Part>,
    faces: Vec<(i64, String)>,
}
impl Model {
    fn overrides(&self, face: i64) -> BTreeMap<i64, bool> {
        if face == 0 { BTreeMap::new() } else { self.faces.iter().map(|(id, _)| (*id, *id == face)).collect() }
    }
    fn draws(&self, face: i64, overrides: Option<&BTreeMap<i64, bool>>) -> Result<Vec<Draw>> {
        let defaults = self.overrides(face);
        let own = overrides.unwrap_or(&defaults);
        self.parts
            .iter()
            .filter_map(|p| match self.graph.active(p.go, self.definition.go, own) {
                Ok(true) => Some(Ok(p.draw.clone())),
                Ok(false) => None,
                Err(e) => Some(Err(e)),
            })
            .collect()
    }
}
pub(crate) struct CatsGallery {
    raw: Arc<UnityGallery>,
    models: BTreeMap<String, Arc<Model>>,
    cache: Arc<Mutex<Cache>>,
    raw_links: BTreeMap<String, BTreeSet<String>>,
    runtime: runtime::Runtime,
    registrations: BTreeMap<String, BTreeSet<String>>,
}
impl CatsGallery {
    pub(crate) fn build(game: &UnityGame, raw: UnityGallery, task: &Task) -> Result<Self> {
        let raw = Arc::new(raw);
        let mut models = BTreeMap::new();
        let mut images = BTreeMap::new();
        for (key, r) in &raw.records {
            let s = &raw.sources[r.source];
            images.insert((path_key(&s.parsed.path), s.node, s.parsed.ser.objects[r.index].path_id), key.clone());
        }
        for source in &raw.sources {
            task.check()?;
            let path = &source.parsed.path;
            let leaf = path.file_name().unwrap_or_default().to_string_lossy();
            if !leaf.strip_prefix("level").is_some_and(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())) {
                continue;
            }
            let graph = Arc::new(Graph::read(&source.parsed, task).with_context(|| format!("{}: scene structure", path.display()))?);
            for definition in &graph.definitions {
                let node = graph.nodes.get(&definition.go).context("CG root missing")?;
                let camera = graph.cameras.iter().find(|c| graph.nodes.get(&c.go).is_some_and(|n| n.tag == 5)).context("CG main camera missing")?;
                let (cm, _) = graph.matrix(camera.go)?;
                ensure!(
                    (cm[0] - 1.).abs() < 0.0001 && cm[1].abs() < 0.0001 && cm[2].abs() < 0.0001 && (cm[3] - 1.).abs() < 0.0001,
                    "rotated/scaled camera not implemented"
                );
                let scale = SIZE[1] as f32 / (2. * camera.half_height);
                let project = [scale, 0., 0., -scale, SIZE[0] as f32 / 2. - cm[4] * scale, SIZE[1] as f32 / 2. + cm[5] * scale];
                let members = graph.descendants(definition.go)?.into_iter().collect::<BTreeSet<_>>();
                let mut parts = Vec::new();
                for sprite in graph.sprites.values() {
                    if !members.contains(&sprite.go) || !sprite.enabled || sprite.sprite.id == 0 {
                        continue;
                    }
                    let n = graph.nodes.get(&sprite.go).context("renderer GameObject missing")?;
                    ensure!(n.layer < 32, "invalid renderer layer");
                    if camera.mask & (1 << n.layer) == 0 {
                        continue;
                    }
                    let id = target(&source.parsed, source.node, sprite.sprite)?;
                    let key = images.get(&id).context("CG Sprite pointer is absent from image inventory")?;
                    let r = &raw.records[key];
                    ensure!(r.class_id == 213, "renderer pointer is not a Sprite");
                    let v = raw.value(r)?;
                    let rect = v.get("m_Rect").context("Sprite rect missing")?;
                    let pivot = v.get("m_Pivot").context("Sprite pivot missing")?;
                    let ppu = field(&v, "m_PixelsToUnits")?;
                    let w = field(rect, "width")?;
                    let h = field(rect, "height")?;
                    ensure!(ppu > 0. && w > 0. && h > 0., "invalid Sprite canvas");
                    let fx = if sprite.flip[0] { -1. } else { 1. };
                    let fy = if sprite.flip[1] { -1. } else { 1. };
                    let local = [fx / ppu, 0., 0., -fy / ppu, -fx * field(pivot, "x")? * w / ppu, fy * (1. - field(pivot, "y")?) * h / ppu];
                    let (world, z) = graph.matrix(sprite.go)?;
                    let (blend, base, extra) = if let Some(effect) = graph.effects.get(&sprite.go) {
                        (
                            match effect.blend {
                                4 => Blend::LinearBurn,
                                9 => Blend::LinearDodge,
                                _ => anyhow::bail!("unsupported CG blend {}", effect.blend),
                            },
                            effect.base,
                            effect.extra,
                        )
                    } else {
                        for mat in &sprite.materials {
                            ensure!(mat.id != 0, "CG renderer has no material");
                            let p = target(&source.parsed, source.node, *mat)?;
                            let src = raw.sources.iter().find(|s| path_key(&s.parsed.path) == p.0 && s.node == p.1).context("material source missing")?;
                            let obj = src.parsed.ser.objects.iter().find(|o| o.path_id == p.2).context("material object missing")?;
                            let name = vnab_unity_browser::game::quick_name(src.parsed.ser.object_bytes(&src.parsed.data, obj)?).unwrap_or_default();
                            ensure!(name == "Sprites-Default", "unverified CG material: {name}");
                        }
                        (Blend::Over, [1.; 4], [0.; 4])
                    };
                    parts.push(Part {
                        go: sprite.go,
                        draw: Draw { key: key.clone(), name: n.name.clone(), matrix: mul(project, mul(world, local)), color: sprite.color, blend, base, extra },
                        z,
                        order: sprite.order,
                        layer: sprite.layer,
                    });
                }
                ensure!(!parts.is_empty(), "CG definition has no renderers");
                ensure!(parts.iter().all(|p| p.layer == 0), "non-default sorting layer needs priority mapping");
                parts.sort_by(|a, b| a.order.cmp(&b.order).then_with(|| b.z.total_cmp(&a.z)).then_with(|| a.go.cmp(&b.go)));
                let faces = graph
                    .children(definition.face)?
                    .into_iter()
                    .map(|id| Ok((id, graph.nodes.get(&id).context("face object missing")?.name.clone())))
                    .collect::<Result<Vec<_>>>()?;
                let key = format!("cats:cg:{leaf}:{}", definition.component);
                let origin = format!("{leaf} / CgData#{} / GameObject#{}", definition.component, definition.go);
                models.insert(key, Arc::new(Model { graph: graph.clone(), definition: definition.clone(), label: node.name.clone(), origin, parts, faces }));
            }
        }
        let mut raw_links: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        for model in models.values() {
            for part in &model.parts {
                raw_links.entry(part.draw.key.clone()).or_default().insert(model.label.clone());
                let record = &raw.records[&part.draw.key];
                let source = &raw.sources[record.source];
                let value = raw.value(record)?;
                let tex = value.get("m_RD").and_then(|rd| rd.get("texture")).context("Sprite texture pointer missing")?;
                let file = i32::try_from(tex.get("m_FileID").and_then(unity::Value::as_i64).context("texture file ID")?)?;
                let id = tex.get("m_PathID").and_then(unity::Value::as_i64).context("texture PathID")?;
                if let Some(key) = images.get(&target(&source.parsed, source.node, binary::Ptr { file, id })?) {
                    raw_links.entry(key.clone()).or_default().insert(model.label.clone());
                }
            }
        }
        let cache = Arc::new(Mutex::new(Cache::default()));
        let runtime = runtime::Runtime::read(game, raw.clone(), cache.clone(), task)?;
        let registrations = registrations::read(&raw, task)?;
        Ok(Self { raw, models, cache, raw_links, runtime, registrations })
    }
    fn record(&self, item: &str, variant: &str) -> Result<(Arc<Model>, i64)> {
        let model = self.models.get(item).context("CG model not found")?.clone();
        let face = variant.strip_prefix(&format!("{item}:face:")).context("CG variant belongs to another model")?.parse::<i64>()?;
        ensure!(face == 0 || model.faces.iter().any(|(id, _)| *id == face), "CG face missing");
        Ok((model, face))
    }
    fn runtime_frame(&self, scene: &vnab_core::scene::Scene, task: &Task, max: Option<u32>) -> Result<Frame> {
        let sample = scene.source.sample(vnab_core::scene::Request { time: 0., seed: 1, inputs: Vec::new() }, task)?;
        #[cfg(windows)]
        {
            vnab_scene::Renderer::new(scene.size, max.unwrap_or(1920))?.render(&sample, scene.source.as_ref(), task)
        }
        #[cfg(not(windows))]
        {
            let mut textures = HashMap::new();
            for d in &sample.draws {
                textures.insert(d.texture.clone(), scene.source.texture(&d.texture, task)?);
            }
            let _ = max;
            vnab_scene::reference::render(scene.size, &sample, &textures, task)
        }
    }
    fn pixels(&self, draws: &[Draw], task: &Task) -> Result<HashMap<String, Arc<Frame>>> {
        load_images(&self.raw, &self.cache, draws, task)
    }
    fn frame(&self, model: &Model, face: i64, max: Option<u32>, task: &Task) -> Result<Frame> {
        let mut draws = model.draws(face, None)?;
        let images = self.pixels(&draws, task)?;
        let scale = max.map_or(1., |n| (n as f32 / SIZE[0] as f32).min(1.));
        for draw in &mut draws {
            draw.matrix = draw.matrix.map(|x| x * scale);
        }
        raster::render([(SIZE[0] as f32 * scale).round() as u32, (SIZE[1] as f32 * scale).round() as u32], &draws, &images, task, true)
    }
}
fn load_images(raw: &UnityGallery, cache: &Mutex<Cache>, draws: &[Draw], task: &Task) -> Result<HashMap<String, Arc<Frame>>> {
    let mut images = HashMap::new();
    for d in draws {
        task.check()?;
        if images.contains_key(&d.key) {
            continue;
        }
        let cached = cache.lock().unwrap_or_else(|e| e.into_inner()).get(&d.key);
        let f = if let Some(f) = cached {
            f
        } else {
            let f = Arc::new(raw.composition_frame(&d.key, task)?);
            cache.lock().unwrap_or_else(|e| e.into_inner()).insert(d.key.clone(), f.clone());
            f
        };
        let bytes = images.values().map(|f: &Arc<Frame>| f.pixels.len()).sum::<usize>();
        ensure!(bytes.checked_add(f.pixels.len()).is_some_and(|n| n <= 128 * 1024 * 1024), "CG decoded textures exceed 128 MiB per composition");
        images.insert(d.key.clone(), f);
    }
    Ok(images)
}
impl Gallery for CatsGallery {
    fn index(&self) -> Vec<GalleryGroup> {
        let mut groups = self.raw.index();
        for g in &mut groups {
            for i in &mut g.items {
                if i.key.ends_with(":cg_unverified") {
                    i.label = tr!("CG 原始素材", "CG source assets").into();
                }
            }
        }
        let items = self.models.iter().map(|(k, m)| GalleryItem::new(k, &m.label, Some(m.faces.len() + 1))).collect::<Vec<_>>();
        if !items.is_empty() {
            groups.push(GalleryGroup { name: tr!("场景 CG", "Scene CG").into(), shelf: Shelf::Cg, items });
        }
        groups.push(GalleryGroup {
            name: tr!("剧情演出", "Story playback").into(),
            shelf: Shelf::Cg,
            items: self.models.iter().map(|(key, m)| GalleryItem::new(format!("{key}:play"), m.label.clone(), None)).collect(),
        });
        groups
    }
    fn stamp(&self) -> Option<String> {
        self.raw.stamp().map(|s| format!("cats-scene-v4:{s}"))
    }
    fn facets(&self, item: &str) -> Vec<vnab_core::engine::Facet> {
        if let Some(model) = item.strip_suffix(":play").and_then(|key| self.models.get(key)) {
            self.runtime.facets(model, &BTreeMap::new())
        } else {
            self.raw.facets(item)
        }
    }
    fn facets_with(&self, item: &str, selected: &BTreeMap<String, String>) -> Vec<vnab_core::engine::Facet> {
        if let Some(model) = item.strip_suffix(":play").and_then(|k| self.models.get(k)) {
            self.runtime.facets(model, selected)
        } else {
            self.raw.facets_with(item, selected)
        }
    }
    fn variants_with(&self, item: &str, selected: &BTreeMap<String, String>) -> Vec<(String, String)> {
        if let Some(model) = item.strip_suffix(":play").and_then(|key| self.models.get(key)) {
            self.runtime.variants(model, item, selected)
        } else {
            self.variants(item)
        }
    }
    fn variants(&self, item: &str) -> Vec<(String, String)> {
        if let Some(model) = item.strip_suffix(":play").and_then(|key| self.models.get(key)) {
            return self.runtime.variants(model, item, &BTreeMap::new());
        }
        if let Some(m) = self.models.get(item) {
            std::iter::once((format!("{item}:face:0"), tr!("场景默认", "Scene default").into()))
                .chain(m.faces.iter().map(|(id, n)| (format!("{item}:face:{id}"), n.clone())))
                .collect()
        } else {
            self.raw.variants(item)
        }
    }
    fn render(&self, item: &str, variant: &str, task: &Task) -> Result<Vec<Frame>> {
        if let Some(model) = item.strip_suffix(":play").and_then(|key| self.models.get(key)) {
            let scene = self.runtime.open(model.clone(), item, variant)?;
            return Ok(vec![self.runtime_frame(&scene, task, None)?]);
        }
        if !item.starts_with("cats:") {
            return self.raw.render(item, variant, task);
        }
        let (m, f) = self.record(item, variant)?;
        Ok(vec![self.frame(&m, f, None, task)?])
    }
    fn thumb(&self, item: &str, variant: &str, max: u32) -> Result<Option<Frame>> {
        if let Some(model) = item.strip_suffix(":play").and_then(|key| self.models.get(key)) {
            let scene = self.runtime.open(model.clone(), item, variant)?;
            return Ok(Some(self.runtime_frame(&scene, &Task::silent(), Some(max.max(1)))?));
        }
        if !item.starts_with("cats:") {
            return self.raw.thumb(item, variant, max);
        }
        let (m, f) = self.record(item, variant)?;
        Ok(Some(self.frame(&m, f, Some(max.max(1)), &Task::silent())?))
    }
    fn media(&self, item: &str, variant: &str, task: &Task) -> Result<Option<GalleryMedia>> {
        if let Some(model) = item.strip_suffix(":play").and_then(|key| self.models.get(key)) {
            return Ok(Some(GalleryMedia::Scene(self.runtime.open(model.clone(), item, variant)?)));
        }
        if !item.starts_with("cats:") {
            return self.raw.media(item, variant, task);
        }
        let (m, face) = self.record(item, variant)?;
        let own = m.overrides(face);
        let mut layers = Vec::new();
        let mut ids = Vec::new();
        let mut indexes = BTreeMap::new();
        let display = m.graph.children(m.definition.go)?.get(1).copied().context("CgDisplay root missing")?;
        for go in m.graph.descendants(display)? {
            let node = &m.graph.nodes[&go];
            let transform = m.graph.transform(go)?;
            let parent = m.graph.transforms.get(&transform.parent).and_then(|t| indexes.get(&t.go)).copied();
            let index = layers.len();
            indexes.insert(go, index);
            ids.push((go, None));
            layers.push(LayerInfo {
                name: node.name.clone(),
                parent,
                group: true,
                left: 0,
                top: 0,
                width: 1920,
                height: 1080,
                opacity: 255,
                visible: own.get(&go).copied().unwrap_or(node.active),
                blend: "normal".into(),
                blend_title: tr!("正常", "Normal").into(),
                pixels: false,
                note: Some(format!("{} / GameObject#{go}", m.origin)),
                label: None,
                exclusive: go == m.definition.face,
                props: Vec::new(),
                placeholder: false,
            });
            for (p, part) in m.parts.iter().enumerate().filter(|(_, p)| p.go == go) {
                ids.push((go, Some(p)));
                layers.push(LayerInfo {
                    name: part.draw.name.clone(),
                    parent: Some(index),
                    group: false,
                    left: 0,
                    top: 0,
                    width: 1920,
                    height: 1080,
                    opacity: 255,
                    visible: true,
                    blend: format!("{:?}", part.draw.blend),
                    blend_title: format!("{:?}", part.draw.blend),
                    pixels: true,
                    note: Some(part.draw.key.clone()),
                    label: None,
                    exclusive: false,
                    props: Vec::new(),
                    placeholder: false,
                });
            }
        }
        let choices =
            m.faces.iter().filter_map(|(id, n)| indexes.get(id).map(|&index| LayerVariant { key: id.to_string(), label: n.clone(), index })).collect();
        let composite = self.frame(&m, face, None, task)?;
        let source = Arc::new(Layers { model: m, raw: self.raw.clone(), cache: self.cache.clone(), ids, choices });
        Ok(Some(GalleryMedia::Layered(Layered { width: SIZE[0], height: SIZE[1], layers, composite, source, export_dir: None })))
    }
    fn info(&self, item: &str, variant: &str) -> Option<GalleryInfo> {
        if let Some(model) = item.strip_suffix(":play").and_then(|key| self.models.get(key)) {
            let status = self.runtime.info(model, item, variant);
            return Some(GalleryInfo {
                group: model.label.clone(),
                kind: status.as_ref().cloned().unwrap_or_else(|_| tr!("剧情播放", "Story playback").into()),
                canvas: (1920, 1080),
                frames: 1,
                problem: status.err().map(|e| format!("{e:#}")),
                ..GalleryInfo::default()
            });
        }
        if !item.starts_with("cats:") {
            let mut info = self.raw.info(item, variant)?;
            if let Some(record) = self.raw.records.get(variant).filter(|r| r.group.ends_with(":cg_unverified")) {
                let source = &self.raw.sources[record.source];
                let object = &source.parsed.ser.objects[record.index];
                let links = self.raw_links.get(variant).map(|names| names.iter().cloned().collect::<Vec<_>>().join(" / "));
                info.kind = if let Some(names) = &links {
                    trf!("CG 原始素材 · 场景引用：{names}", "CG source asset · Scenes: {names}")
                } else if self.registrations.contains_key(variant) && !self.runtime.configured(variant) {
                    tr!("独立素材 · 已解析场景和配置未引用", "Standalone asset · No reference in parsed scenes/settings").into()
                } else {
                    tr!("CG 原始素材 · 场景引用待核对", "CG source asset · Scene reference unverified").into()
                };
                info.group = tr!("CG 原始素材", "CG source assets").into();
                info.layers.push(GalleryLayer {
                    name: record.name.clone(),
                    source: source.parsed.path.display().to_string(),
                    note: format!(
                        "node {} / PathID {} / ClassID {}\n{}",
                        source.node,
                        object.path_id,
                        record.class_id,
                        self.registrations.get(variant).map(|v| v.iter().cloned().collect::<Vec<_>>().join("\n")).unwrap_or_default()
                    ),
                    ..GalleryLayer::default()
                });
            }
            return Some(info);
        }
        let (m, face) = self.record(item, variant).ok()?;
        let result = m.draws(face, None);
        let problem = result.as_ref().err().map(|e| format!("{e:#}"));
        let layers = result
            .unwrap_or_default()
            .into_iter()
            .map(|d| GalleryLayer {
                name: d.name.clone(),
                label: d.name,
                offset: (d.matrix[4].round() as i32, d.matrix[5].round() as i32),
                size: (0, 0),
                note: format!("{} / {:?} / {:?}", m.origin, d.blend, d.matrix),
                source: d.key,
            })
            .collect();
        Some(GalleryInfo {
            group: m.label.clone(), kind: tr!("场景合成", "Scene composition").into(), canvas: (SIZE[0], SIZE[1]), frames: 1, layers, problem
        })
    }
    fn backgrounds(&self) -> Vec<(String, String)> {
        self.raw.backgrounds()
    }
    fn background(&self, key: &str) -> Result<Option<Frame>> {
        self.raw.background(key)
    }
    fn export(&self, items: &[(String, String)], out: &Path, task: &Task) -> Result<usize> {
        let mut count = 0;
        for (item, variant) in items {
            task.check()?;
            if item.ends_with(":play") {
                let frames = self.render(item, variant, task)?;
                let frame = frames.first().context("runtime export has no frame")?;
                let dir = out.join("cg");
                std::fs::create_dir_all(&dir)?;
                let mut e =
                    png::Encoder::new(std::io::BufWriter::new(std::fs::File::create(dir.join(runtime_export_name(item, variant)))?), frame.width, frame.height);
                e.set_color(png::ColorType::Rgba);
                e.set_depth(png::BitDepth::Eight);
                e.write_header()?.write_image_data(&frame.pixels)?;
                count += 1;
                continue;
            }
            if !item.starts_with("cats:") {
                count += self.raw.export(&[(item.clone(), variant.clone())], out, task)?;
                continue;
            }
            let (m, f) = self.record(item, variant)?;
            let frame = self.frame(&m, f, None, task)?;
            let dir = out.join("cg");
            std::fs::create_dir_all(&dir)?;
            let name = item.replace(':', "_");
            let file = std::fs::File::create(dir.join(format!("{name}_{f}.png")))?;
            let mut e = png::Encoder::new(std::io::BufWriter::new(file), frame.width, frame.height);
            e.set_color(png::ColorType::Rgba);
            e.set_depth(png::BitDepth::Eight);
            e.write_header()?.write_image_data(&frame.pixels)?;
            count += 1;
        }
        Ok(count)
    }
}
struct Layers {
    model: Arc<Model>,
    raw: Arc<UnityGallery>,
    cache: Arc<Mutex<Cache>>,
    ids: Vec<(i64, Option<usize>)>,
    choices: Vec<LayerVariant>,
}
impl LayerSource for Layers {
    fn select(&self, own: &[bool], index: usize, on: bool) -> Option<Vec<bool>> {
        if !on || own.len() != self.ids.len() || !self.choices.iter().any(|c| c.index == index) {
            return None;
        }
        let mut out = own.to_vec();
        for choice in &self.choices {
            out[choice.index] = choice.index == index;
        }
        let go = self.ids[index].0;
        let mut current = self.model.graph.transform(go).ok()?;
        let mut seen = BTreeSet::new();
        while seen.insert(current.go) && seen.len() < 128 {
            if let Some(i) = self.ids.iter().position(|(go, part)| *go == current.go && part.is_none()) {
                out[i] = true;
            }
            if current.parent == 0 {
                break;
            }
            current = self.model.graph.transforms.get(&current.parent)?;
        }
        Some(out)
    }
    fn compose(&self, own: &[bool]) -> Result<Frame> {
        ensure!(own.len() == self.ids.len(), "CG layer state length mismatch");
        let overrides = self.ids.iter().zip(own).filter_map(|((go, p), v)| p.is_none().then_some((*go, *v))).collect::<BTreeMap<_, _>>();
        let mut draws = Vec::new();
        for (i, part) in self.model.parts.iter().enumerate() {
            let on = self.ids.iter().zip(own).find(|((_, p), _)| *p == Some(i)).is_some_and(|(_, v)| *v);
            if on && self.model.graph.active(part.go, self.model.definition.go, &overrides)? {
                draws.push(part.draw.clone());
            }
        }
        let task = Task::silent();
        let images = load_images(&self.raw, &self.cache, &draws, &task)?;
        raster::render(SIZE, &draws, &images, &task, true)
    }
    fn layer(&self, index: usize) -> Result<Frame> {
        let p = self.ids.get(index).and_then(|(_, p)| *p).context("group has no pixels")?;
        let mut draw = self.model.parts[p].draw.clone();
        draw.blend = Blend::Over;
        let task = Task::silent();
        let images = load_images(&self.raw, &self.cache, &[draw.clone()], &task)?;
        raster::render(SIZE, &[draw], &images, &task, false)
    }
    // Gallery::variants/thumb already provides the scene's face list. Do not
    // start a second strip which composes every face at full export resolution.
    // Layer toggles still use select() for the same exclusive groups.
    fn variants(&self) -> &[LayerVariant] {
        &[]
    }
}
#[cfg(test)]
mod tests;
