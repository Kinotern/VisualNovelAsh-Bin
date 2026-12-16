//! Gallery adapter. The same immutable plan drives thumbnails, preview and export.
use super::{
    Asset, blocks,
    definitions::Definitions,
    render::{Plan, point},
    scenes,
};
use anyhow::{Context, Result, ensure};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    path::Path,
    sync::{Arc, Mutex},
};
use vnab_core::{
    Task,
    browse::Frame,
    engine::{Gallery, GalleryGroup, GalleryInfo, GalleryItem, GalleryLayer, Shelf},
    log::Cat,
};
use vnab_unity_browser::{gallery::UnityGallery, game::UnityGame};

struct Record {
    dynamic: Option<Vec<super::runtime::Root>>,
    group: String,
    label: String,
    plan: Result<Arc<Plan>, String>,
    notes: Vec<String>,
    origin: String,
    shelf: Shelf,
}
#[derive(Default)]
struct Cache {
    frames: HashMap<String, (Arc<Frame>, u64)>,
    bytes: usize,
    clock: u64,
}
impl Cache {
    fn get(&mut self, key: &str) -> Option<Arc<Frame>> {
        self.clock += 1;
        let (f, t) = self.frames.get_mut(key)?;
        *t = self.clock;
        Some(f.clone())
    }
    fn insert(&mut self, key: String, frame: Arc<Frame>) {
        const LIMIT: usize = 128 * 1024 * 1024;
        if frame.pixels.len() > LIMIT {
            return;
        }
        if let Some((old, _)) = self.frames.remove(&key) {
            self.bytes -= old.pixels.len()
        }
        while self.bytes + frame.pixels.len() > LIMIT {
            let Some(key) = self.frames.iter().min_by_key(|(_, (_, t))| *t).map(|(k, _)| k.clone()) else { break };
            if let Some((old, _)) = self.frames.remove(&key) {
                self.bytes -= old.pixels.len()
            }
        }
        self.clock += 1;
        self.bytes += frame.pixels.len();
        self.frames.insert(key, (frame, self.clock));
    }
}
pub(crate) struct PlusGallery {
    program: Arc<super::runtime::Program>,
    raw: Arc<UnityGallery>,
    groups: Vec<GalleryGroup>,
    variants: HashMap<String, Vec<(String, String)>>,
    records: HashMap<String, Record>,
    cache: Mutex<Cache>,
}
fn role(key: &str) -> Option<&str> {
    let tag = key.split(' ').next()?;
    ["monika", "natsuki", "sayori", "yuri"].contains(&tag).then_some(tag)
}
fn add(records: &mut HashMap<String, Record>, buckets: &mut BTreeMap<(u8, String), Vec<(String, String)>>, key: String, record: Record) {
    let shelf = match record.shelf {
        Shelf::Sprite => 0,
        Shelf::Cg => 1,
        Shelf::Other => 2,
    };
    buckets.entry((shelf, record.group.clone())).or_default().push((key.clone(), record.label.clone()));
    records.insert(key, record);
}
fn prepare_runtime(
    program: &Arc<super::runtime::Program>, raw: &Arc<UnityGallery>, roots: Vec<super::runtime::Root>, size: [u32; 2], notes: &mut Vec<String>,
) -> Option<Vec<super::runtime::Root>> {
    if !roots
        .iter()
        .any(|r| program.dynamic(&r.key) || program.dynamic(&r.transform) || r.layer_runtime.as_ref().is_some_and(|s| program.dynamic(&s.transform)))
    {
        return None;
    }
    match program.open(raw.clone(), roots.clone(), size) {
        Ok(_) => {
            notes.retain(|n| {
                !n.contains("未叠加")
                    && !n.contains("首段动画终点")
                    && !n.contains("首个已声明布局")
                    && !n.starts_with("灯光关键帧")
                    && !n.contains("随机分支取值")
            });
            notes.push("可实时播放；同一标签的表情按脚本替换".into());
            let flags = program.audio_flags(&roots);
            if !flags.is_empty() {
                notes.push(format!("部分动作等待游戏音乐信号（{}），独立预览中保持等待", flags.join("、")));
            }
            Some(roots)
        }
        Err(e) => {
            notes.push(format!("动态预览尚未支持：{e:#}"));
            None
        }
    }
}
impl PlusGallery {
    pub fn build(game: &UnityGame, raw: Arc<UnityGallery>, task: &Task) -> Result<Self> {
        let blocks = blocks::load(game, task)?;
        let load_keys = blocks::image_keys(&blocks);
        let prefabs = super::prefab::collect(&raw, &load_keys, task)?;
        let mut defs = Definitions::new(blocks, prefabs);
        let program = Arc::new(super::runtime::Program::new(&defs));
        let mut buckets = BTreeMap::new();
        let mut records = HashMap::new();
        for key in defs.keys() {
            task.check()?;
            let Some(role) = role(&key) else { continue };
            let resolved = defs.resolve(&key);
            if resolved.is_err() && !load_keys.contains(&key) && !defs.blocks.get(&key).is_some_and(|b| !blocks::array(b, "showContents").is_empty()) {
                continue;
            }
            let mut notes = vec![];
            let plan = resolved
                .and_then(|def| {
                    notes = def.notes;
                    let mut plan = (*def.plan).clone();
                    let x = def.delta.values[0];
                    let y = def.delta.values[1];
                    ensure!(x > 0. && y > 0., "角色缩放需要动态布局");
                    if (x - 1.).abs() > 1e-6 || (y - 1.).abs() > 1e-6 {
                        plan.resize([(plan.size[0] as f64 * x).round() as u32, (plan.size[1] as f64 * y).round() as u32])?
                    }
                    plan.portrait_canvas()?;
                    Ok(Arc::new(plan))
                })
                .map_err(|e| format!("{e:#}"));
            let roots = vec![super::runtime::Root::image(key.clone())];
            let dynamic = prepare_runtime(&program, &raw, roots, [1280, 1080], &mut notes);
            add(
                &mut records,
                &mut buckets,
                format!("ddlc:character:{key}"),
                Record {
                    dynamic,
                    group: format!("ddlc:character:{role}"),
                    label: key.clone(),
                    plan,
                    notes,
                    origin: format!("Blocks / {key}；对应 GameObject 预制体"),
                    shelf: Shelf::Sprite,
                },
            );
        }
        let mut scene_count = 0;
        let mut diagnostics = BTreeMap::new();
        let mut seen = HashSet::new();
        // Explicit keyframes, not a fabricated animation or a union of random branches.
        for (time, choice) in [(0., 0), (std::f64::consts::PI * 4., 0), (0., 1)] {
            defs.set_sample(time, choice)?;
            let batch = scenes::collect(&mut defs, task)?;
            for (message, n) in batch.warnings {
                *diagnostics.entry(message).or_insert(0usize) += n;
            }
            for scene in batch.scenes {
                use std::hash::{Hash, Hasher};
                let mut hash = std::collections::hash_map::DefaultHasher::new();
                match &scene.plan {
                    Ok(plan) => {
                        plan.size.hash(&mut hash);
                        for part in &plan.parts {
                            part.asset.key.hash(&mut hash);
                            for n in part.matrix {
                                n.to_bits().hash(&mut hash)
                            }
                            for n in part.color {
                                n.to_bits().hash(&mut hash)
                            }
                        }
                    }
                    Err(error) => {
                        scene.location.hash(&mut hash);
                        error.hash(&mut hash)
                    }
                }
                if !seen.insert(hash.finish()) {
                    continue;
                }
                let group = scene.label.split(' ').next().unwrap_or("CG").to_owned();
                let mut notes = scene.notes;
                let dynamic = prepare_runtime(&program, &raw, scene.roots, [1280, 720], &mut notes);
                // A live program already spans its phases/random choices. The
                // extra static probe passes must not create duplicate entries
                // labelled as a peak phase while playback restarts at t=0.
                if dynamic.is_some() && (time != 0. || choice != 0) {
                    continue;
                }
                let mut sampling = Vec::new();
                if notes.iter().any(|n| n.starts_with("灯光关键帧")) {
                    sampling.push(format!("灯光 t={time:.4}s"));
                }
                if notes.iter().any(|n| n.contains("随机分支取值")) {
                    sampling.push(format!("分支 r={choice}"));
                }
                let sampling = if sampling.is_empty() { String::new() } else { format!(" · {}", sampling.join(" / ")) };
                add(
                    &mut records,
                    &mut buckets,
                    format!("ddlc:scene:{scene_count}"),
                    Record {
                        dynamic,
                        group: format!("ddlc:scene:{group}"),
                        label: format!("{}{sampling} · {}", scene.label, scene.location),
                        plan: scene.plan,
                        notes,
                        origin: format!("Blocks / {}", scene.location),
                        shelf: Shelf::Cg,
                    },
                );
                scene_count += 1;
            }
        }
        // Procedural displayables have no baked Sprite frame. Expose them by
        // their actual declarations instead of silently omitting them.
        for key in program.keys() {
            let roots = vec![super::runtime::Root::image(key.clone())];
            let mut notes = vec!["按游戏视觉声明求值；预览随机数使用可重放种子".into()];
            let dynamic = prepare_runtime(&program, &raw, roots, [1280, 720], &mut notes);
            let plan = if dynamic.is_some() { Ok(Arc::new(Plan { size: [1280, 720], parts: vec![] })) } else { Err(notes.last().cloned().unwrap_or_default()) };
            add(
                &mut records,
                &mut buckets,
                format!("ddlc:effect:{key}"),
                Record {
                    dynamic,
                    group: "ddlc:effect:程序特效".into(),
                    label: key.clone(),
                    plan,
                    notes,
                    origin: format!("Blocks / {key}"),
                    shelf: Shelf::Other,
                },
            );
        }
        let sprite_count = records.values().filter(|r| r.shelf == Shelf::Sprite && r.plan.is_ok()).count();
        let mut groups = vec![];
        let mut variants = HashMap::new();
        for shelf in Shelf::ALL {
            let id = match shelf {
                Shelf::Sprite => 0,
                Shelf::Cg => 1,
                Shelf::Other => 2,
            };
            let mut items = vec![];
            for ((_, key), members) in buckets.iter_mut().filter(|((s, _), _)| *s == id) {
                members.sort_by(|a, b| a.1.cmp(&b.1));
                items.push(GalleryItem::new(key.clone(), key.rsplit(':').next().unwrap_or(key), Some(members.len())));
                variants.insert(key.clone(), members.clone());
            }
            if !items.is_empty() {
                groups.push(GalleryGroup {
                    name: if shelf == Shelf::Sprite { tr!("角色组合", "Character compositions").into() } else { tr!("剧情 CG", "Story CG").into() },
                    shelf,
                    items,
                })
            }
        }
        // Keep every raw object reachable without mixing face/body fragments into the
        // default character and full-scene categories.
        for group in raw.index() {
            groups.push(GalleryGroup { name: format!("{} · {}", tr!("原始素材", "Raw assets"), group.name), shelf: Shelf::Other, items: group.items });
        }
        task.info(Cat::Read, format!("DDLC Plus：{sprite_count} 个角色组合，{scene_count} 个脚本 CG 状态，{} 条静态分析诊断", diagnostics.len()));
        for (message, count) in diagnostics {
            task.warn(Cat::Read, format!("{message}（{count} 次）"));
        }
        Ok(Self { program, raw, groups, variants, records, cache: Mutex::new(Cache::default()) })
    }
    fn record(&self, item: &str, variant: &str) -> Result<&Record> {
        let r = self.records.get(variant).context("找不到组合")?;
        ensure!(r.group == item, "组合不属于所选分组");
        Ok(r)
    }
    fn source(&self, asset: &Asset, task: &Task) -> Result<Arc<Frame>> {
        if let Some(color) = asset.key.strip_prefix("solid:#") {
            ensure!([6, 8].contains(&color.len()) && color.bytes().all(|b| b.is_ascii_hexdigit()), "invalid Solid color");
            let mut pixels = (0..color.len()).step_by(2).map(|i| u8::from_str_radix(&color[i..i + 2], 16)).collect::<Result<Vec<_>, _>>()?;
            if pixels.len() == 3 {
                pixels.push(255)
            }
            return Ok(Arc::new(Frame { width: 1, height: 1, channels: 4, pixels, delay_ms: 0 }));
        }
        if let Some(frame) = self.cache.lock().map_err(|_| anyhow::anyhow!("image cache poisoned"))?.get(&asset.key) {
            return Ok(frame);
        }
        let frame = Arc::new(self.raw.composition_frame(&asset.key, task)?);
        ensure!([frame.width, frame.height] == asset.size, "Sprite 原始画布尺寸与组合声明不一致");
        for key in &asset.alternatives {
            let other = self.raw.composition_frame(key, task)?;
            ensure!(other.width == frame.width && other.height == frame.height && other.pixels == frame.pixels, "同名资源存在不同内容，无法确定唯一来源")
        }
        self.cache.lock().map_err(|_| anyhow::anyhow!("image cache poisoned"))?.insert(asset.key.clone(), frame.clone());
        Ok(frame)
    }
    fn frame(&self, r: &Record, task: &Task, max: Option<u32>) -> Result<Frame> {
        if let Some(roots) = &r.dynamic {
            let size = r.plan.as_ref().map(|p| p.size).unwrap_or([1280, 720]);
            let scene = self.program.open(self.raw.clone(), roots.clone(), size)?;
            return super::runtime::reference(&scene, 0., max, task);
        }
        r.plan.as_ref().map_err(|e| anyhow::anyhow!("{e}"))?.frame(task, max, |a| self.source(a, task))
    }
}
impl Gallery for PlusGallery {
    fn index(&self) -> Vec<GalleryGroup> {
        self.groups.clone()
    }
    fn stamp(&self) -> Option<String> {
        self.raw.stamp().map(|s| format!("ddlc-plus-script-v4:{s}"))
    }
    fn variants(&self, item: &str) -> Vec<(String, String)> {
        self.variants.get(item).cloned().unwrap_or_else(|| self.raw.variants(item))
    }
    fn render(&self, item: &str, variant: &str, task: &Task) -> Result<Vec<Frame>> {
        if !variant.starts_with("ddlc:") {
            return self.raw.render(item, variant, task);
        }
        Ok(vec![self.frame(self.record(item, variant)?, task, None)?])
    }
    fn media(&self, item: &str, variant: &str, task: &Task) -> Result<Option<vnab_core::engine::GalleryMedia>> {
        task.check()?;
        if !variant.starts_with("ddlc:") {
            return self.raw.media(item, variant, task);
        }
        let r = self.record(item, variant)?;
        let Some(roots) = &r.dynamic else { return Ok(None) };
        let size = r.plan.as_ref().map(|p| p.size).unwrap_or([1280, 720]);
        Ok(Some(vnab_core::engine::GalleryMedia::Scene(self.program.open(self.raw.clone(), roots.clone(), size)?)))
    }
    fn thumb(&self, item: &str, variant: &str, max_px: u32) -> Result<Option<Frame>> {
        if !variant.starts_with("ddlc:") {
            return self.raw.thumb(item, variant, max_px);
        }
        Ok(Some(self.frame(self.record(item, variant)?, &Task::silent(), Some(max_px))?))
    }
    fn backgrounds(&self) -> Vec<(String, String)> {
        self.raw.backgrounds()
    }
    fn background(&self, key: &str) -> Result<Option<Frame>> {
        self.raw.background(key)
    }
    fn info(&self, item: &str, variant: &str) -> Option<GalleryInfo> {
        if !variant.starts_with("ddlc:") {
            return self.raw.info(item, variant);
        }
        let r = self.record(item, variant).ok()?;
        let (plan, problem) = match &r.plan {
            Ok(p) => (Some(p), None),
            Err(e) => (None, Some(e.clone())),
        };
        let layers = plan
            .map(|p| {
                p.parts
                    .iter()
                    .map(|part| {
                        let at = point(part.matrix, 0., 0.);
                        GalleryLayer {
                            name: part.name.clone(),
                            offset: (at[0].round() as i32, at[1].round() as i32),
                            size: (part.asset.size[0], part.asset.size[1]),
                            label: part.name.clone(),
                            note: format!("{}\n变换 {:?}\n{}", r.origin, part.matrix, r.notes.join("；")),
                            source: part.asset.key.clone(),
                        }
                    })
                    .collect()
            })
            .unwrap_or_default();
        Some(GalleryInfo {
            group: r.group.rsplit(':').next()?.into(),
            kind: format!("{}{} · {}", if r.dynamic.is_some() { "实时动画 · " } else { "" }, r.label, r.notes.join("；")),
            canvas: plan.map_or((0, 0), |p| (p.size[0], p.size[1])),
            frames: 1,
            layers,
            problem,
        })
    }
    fn export(&self, items: &[(String, String)], out: &Path, task: &Task) -> Result<usize> {
        let mut count = 0;
        for (item, variant) in items {
            task.check()?;
            if !variant.starts_with("ddlc:") {
                count += self.raw.export(&[(item.clone(), variant.clone())], out, task)?;
                continue;
            }
            let r = self.record(item, variant)?;
            let result = (|| -> Result<()> {
                let frame = self.frame(r, task, None)?;
                let folder = out.join(if r.shelf == Shelf::Sprite { "sprite" } else { "cg" });
                std::fs::create_dir_all(&folder)?;
                let safe: String = r.label.chars().map(|c| if c.is_control() || "<>:\"/\\|?*".contains(c) { '_' } else { c }).take(120).collect();
                let safe = safe.trim_end_matches([' ', '.']);
                let id = variant.rsplit(':').next().unwrap_or("image").replace([' ', '.'], "_");
                let id: String = id.chars().filter(|c| c.is_alphanumeric() || *c == '_').take(50).collect();
                let path = folder.join(format!("{safe}_{id}.png"));
                let mut encoder = png::Encoder::new(std::io::BufWriter::new(std::fs::File::create(path)?), frame.width, frame.height);
                encoder.set_color(png::ColorType::Rgba);
                encoder.set_depth(png::BitDepth::Eight);
                encoder.write_header()?.write_image_data(&frame.pixels)?;
                Ok(())
            })();
            match result {
                Ok(()) => count += 1,
                Err(e) => task.warn(Cat::Export, format!("{}：{e:#}", r.label)),
            }
        }
        Ok(count)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    #[ignore = "requires local DDLC Plus installation"]
    fn ddlcplus_script_gallery() -> Result<()> {
        let root = std::path::PathBuf::from(std::env::var("VNAB_DDLCPLUS_GAME")?);
        let game = UnityGame::new(&root, &crate::engine::ADAPTER);
        let task = Task::silent();
        let raw = Arc::new(UnityGallery::build(&game, &task)?);
        let start = std::time::Instant::now();
        let gallery = PlusGallery::build(&game, raw, &task)?;
        let output = std::path::PathBuf::from(std::env::var("VNAB_DDLCPLUS_RESEARCH")?);
        std::fs::create_dir_all(&output)?;
        let mut report = String::new();
        let mut good = [0usize; 2];
        let mut bad = [0usize; 2];
        let mut selected = vec![];
        let mut keys: Vec<_> = gallery.records.keys().cloned().collect();
        keys.sort();
        for key in keys {
            let r = &gallery.records[&key];
            if r.shelf == Shelf::Other {
                continue;
            }
            let i = usize::from(r.shelf == Shelf::Cg);
            if let Err(e) = &r.plan {
                bad[i] += 1;
                report.push_str(&format!("BAD {key}: {e}\n"));
                continue;
            }
            good[i] += 1;
            let plan = r.plan.as_ref().unwrap();
            report.push_str(&format!(
                "OK {key}: {} {} parts={} source={} notes={}\n",
                plan.size[0],
                plan.size[1],
                plan.parts.len(),
                r.origin,
                r.notes.join(";")
            ));
            if std::env::var_os("VNAB_DDLCPLUS_AUDIT_FRAMES").is_some() {
                let frame = gallery.frame(r, &task, Some(96))?;
                frame.check()?;
            }
            if (r.shelf == Shelf::Cg
                && r.notes.iter().any(|n| n.contains("灯光关键帧"))
                && r.label.contains("t=12.5664")
                && !selected.iter().any(|(_, k): &(String, String)| gallery.records[k].label.contains("t=12.5664")))
                || [
                    "ddlc:character:monika 1a",
                    "ddlc:character:natsuki 2b",
                    "ddlc:character:sayori 1b",
                    "ddlc:character:yuri 3c",
                    "ddlc:character:yuri oneeye",
                    "ddlc:character:yuri stab_6",
                ]
                .contains(&key.as_str())
                || (r.shelf == Shelf::Cg && r.label.contains("n_cg1b"))
                || (r.shelf == Shelf::Cg
                    && ["n_cg2 base", "n_cg2 exp1", "n_cg2 exp2", "s_cg2", "y_cg2", "nm_base", "sn_base", "sy_base"]
                        .iter()
                        .any(|prefix| r.label.starts_with(prefix))
                    && selected.iter().filter(|(_, k): &&(String, String)| gallery.records[k].group == r.group).count() < 3)
            {
                selected.push((r.group.clone(), key));
            }
        }
        std::fs::write(output.join("script-gallery-audit.txt"), report)?;
        println!("SCRIPT GALLERY {:?} good sprites={} CG={} bad sprites={} CG={}", start.elapsed(), good[0], good[1], bad[0], bad[1]);
        for (item, key) in &selected {
            let r = &gallery.records[key];
            let frame = gallery.frame(r, &task, None)?;
            let file = output.join(format!("scene-{}.png", key.replace([':', ' '], "_")));
            let mut encoder = png::Encoder::new(std::fs::File::create(file)?, frame.width, frame.height);
            encoder.set_color(png::ColorType::Rgba);
            encoder.set_depth(png::BitDepth::Eight);
            encoder.write_header()?.write_image_data(&frame.pixels)?;
            println!("SAMPLE {item} {key} {}", r.label);
        }
        ensure!(bad[0] == 0 && bad[1] == 0 && good[0] >= 809 && good[1] > 170, "script composition coverage unexpectedly low");
        Ok(())
    }
}
