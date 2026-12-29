use crate::{
    assets::{Asset, Catalog},
    game::Store,
    playback, sequence,
};
use anyhow::{Context, Result, ensure};
use std::{
    collections::{BTreeMap, HashSet},
    path::Path,
    sync::Arc,
};
use vnab_core::{
    Task,
    browse::Frame,
    engine::{Gallery, GalleryExport, GalleryGroup, GalleryInfo, GalleryItem, GalleryLayer, GalleryMedia, Shelf},
    log::Cat,
};

pub struct Library {
    store: Arc<Store>,
    cat: Arc<Catalog>,
    groups: Vec<GalleryGroup>,
    lp: u32,
    items: BTreeMap<String, Vec<(String, String)>>,
}
fn stem(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path).trim_end_matches(".uasset")
}
fn folder(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(p, _)| p)
}
impl Library {
    pub fn new(store: Arc<Store>, cat: Arc<Catalog>, lp: u32) -> Result<Self> {
        let mut buckets = BTreeMap::<(usize, String, String), Vec<(String, String)>>::new();
        let mut movies = HashSet::new();
        for k in &cat.scenes {
            if matches!(cat.assets.get(k), Some(Asset::Clip(_)))
                && let Ok(Some(path)) = cat.movie_path(k)
            {
                movies.insert(path);
            }
        }
        for (k, asset) in &cat.assets {
            let parent = folder(k).trim_start_matches("Bacchus/");
            let leaf = parent.rsplit('/').next().unwrap_or(parent);
            let name = stem(k);
            let scene = cat.scenes.contains(k);
            let (page, group, label) = match asset {
                Asset::Sequence { .. } if k == sequence::PUKE => (1, tr!("剧情镜头", "Story cameras"), tr!("搜索失败", "Search loss")),
                Asset::Sequence { .. } if k == sequence::GLASS => (2, tr!("蓝图演出", "Blueprint scenes"), tr!("洗杯", "Glass shuffle")),
                Asset::Mouth(_) => (0, tr!("Fam · 嘴形", "Fam · Mouth"), leaf),
                Asset::Clip(_) if scene => (1, tr!("动态 CG", "Movie CG"), tr!("剧情影片", "Story movies")),
                Asset::Clip(_) | Asset::Pair(..) if parent.starts_with("Gameplay/Character/Fam/") || parent.starts_with("EventScript/Event/") => {
                    (0, "Fam", leaf)
                }
                Asset::Flip { .. } if parent.starts_with("Art/Character/Ghost/") && name.ends_with("_Menu") => {
                    (2, tr!("Ghost · 菜单动画", "Ghost · Menu"), leaf)
                }
                Asset::Flip { .. } if parent.starts_with("Art/Character/Ghost/") => (0, "Ghost", leaf),
                Asset::Texture(_, order) if !order.is_empty() && parent.starts_with("Art/Character/Player/") => (0, "Player", leaf),
                Asset::Texture(..) if scene && parent.starts_with("EventScript/Event/") => (1, tr!("剧情 CG", "Event CG"), leaf),
                Asset::Movie(path) if scene && !movies.contains(path.as_str()) => (1, tr!("动态 CG", "Movie CG"), tr!("全屏演出", "Fullscreen")),
                Asset::Movie(path) if movies.contains(path.as_str()) => continue,
                Asset::Movie(_) => (2, tr!("原始视频", "Source movies"), leaf),
                Asset::Texture(..) if parent.starts_with("Art/Enviroment/") => (2, tr!("场景素材", "Environment"), parent),
                Asset::Texture(..) if parent.starts_with("Art/Character/") => (2, tr!("角色原始素材", "Character parts"), parent),
                Asset::Texture(..) if parent.starts_with("Art/UI/") => (2, "UI", parent),
                Asset::Texture(..) if parent.starts_with("EventScript/") => (2, tr!("事件素材", "Event parts"), parent),
                Asset::Texture(..) => (2, tr!("纹理", "Textures"), parent),
                Asset::Sprite(..) => (2, "PaperSprite", parent),
                Asset::Flip { .. } => (2, "PaperFlipbook", parent),
                Asset::Clip(_) | Asset::Pair(..) => (2, tr!("动作素材", "Animation sources"), parent),
                _ => continue,
            };
            buckets.entry((page, group.to_owned(), label.to_owned())).or_default().push((k.clone(), name.to_owned()));
        }
        let mut groups: Vec<GalleryGroup> = vec![];
        let mut items = BTreeMap::new();
        for ((page, group, label), choices) in buckets {
            let shelf = Shelf::ALL[page];
            if groups.last().is_none_or(|g| g.name != group || g.shelf != shelf) {
                groups.push(GalleryGroup { name: group, shelf, items: vec![] });
            }
            let id = choices[0].0.clone();
            groups.last_mut().context("group")?.items.push(GalleryItem::new(&id, label, Some(choices.len())));
            items.insert(id, choices);
        }
        Ok(Self { store, cat, groups, items, lp })
    }
    fn still(&self, v: &str, px: u32, task: &Task) -> Result<Frame> {
        if matches!(self.cat.item(v)?, Asset::Sequence { .. }) {
            let mut f = sequence::play(&self.store, &self.cat, v, self.lp, true, task)?.frames.pop().context("empty sequence")?;
            f.delay_ms = 0;
            playback::resize(f, px)
        } else {
            playback::still(&self.store, &self.cat, v, px, task)
        }
    }
    fn check(&self, item: &str, v: &str) -> Result<()> {
        ensure!(self.items.get(item).is_some_and(|vs| vs.iter().any(|p| p.0 == v)), "invalid variant");
        Ok(())
    }
}
impl Gallery for Library {
    fn index(&self) -> Vec<GalleryGroup> {
        self.groups.clone()
    }
    fn variants(&self, item: &str) -> Vec<(String, String)> {
        self.items.get(item).cloned().unwrap_or_default()
    }
    fn render(&self, item: &str, v: &str, task: &Task) -> Result<Vec<Frame>> {
        self.check(item, v)?;
        if matches!(self.cat.item(v)?, Asset::Mouth(_) | Asset::Sequence { .. }) || self.cat.movie_path(v)?.is_some() {
            return Ok(vec![self.still(v, 0, task)?]);
        }
        Ok(playback::render(&self.store, &self.cat, v, false, task)?.frames)
    }
    fn media(&self, item: &str, v: &str, task: &Task) -> Result<Option<GalleryMedia>> {
        self.check(item, v)?;
        task.check()?;
        if matches!(self.cat.item(v)?, Asset::Sequence { .. }) {
            let p = sequence::play(&self.store, &self.cat, v, self.lp, false, task)?;
            return Ok(Some(GalleryMedia::Animation { frames: p.frames, anim: p.anim }));
        }
        if let Asset::Mouth(m) = self.cat.item(v)? {
            return Ok(Some(GalleryMedia::Scene(m.scene(&self.store, &self.cat)?)));
        }
        if let Some(path) = self.cat.movie_path(v)? {
            return Ok(Some(GalleryMedia::Video(self.store.movie(path)?)));
        }
        if matches!(self.cat.item(v)?, Asset::Pair(..) | Asset::Flip { .. }) || matches!(self.cat.item(v)?,Asset::Texture(t,_) if t.slices>1) {
            let p = playback::render(&self.store, &self.cat, v, false, task)?;
            return Ok(Some(GalleryMedia::Animation { frames: p.frames, anim: p.anim }));
        }
        Ok(None)
    }
    fn thumb(&self, item: &str, v: &str, px: u32) -> Result<Option<Frame>> {
        self.check(item, v)?;
        Ok(Some(self.still(v, px, &Task::silent())?))
    }
    fn info(&self, item: &str, v: &str) -> Option<GalleryInfo> {
        self.check(item, v).ok()?;
        let a = self.cat.item(v).ok()?;
        let mut g = GalleryInfo { group: folder(v).into(), kind: "Unreal".into(), ..Default::default() };
        let mut layer = |path: &str| {
            let source = self.store.files.get(path).map(|(i, _)| self.store.archives[*i].path.display().to_string());
            if source.is_none() {
                g.problem = Some(format!("{}: {path}", tr!("缺少资源", "Missing asset")));
            }
            g.layers.push(GalleryLayer { name: path.to_owned(), source: source.unwrap_or_default(), ..Default::default() });
        };
        match a {
            Asset::Sequence { steps } => {
                g.kind = "Sequencer".into();
                g.frames = *steps;
                g.canvas = if v == sequence::PUKE { (480, 270) } else { (640, 360) };
                layer(v);
            }
            Asset::Mouth(m) => {
                g.kind = tr!("逐帧嘴形", "Mouth track").into();
                g.frames = m.len();
                layer(self.cat.movie_path(&m.movie).ok().flatten().unwrap_or(&m.movie));
                layer(&m.textures[m.selected(0)]);
                if let Some(l) = g.layers.last_mut() {
                    l.note = tr!("首帧嘴形，播放时按帧切换", "Initial mouth pose; follows the frame track").into()
                }
            }
            Asset::Pair(back, front) => {
                g.kind = "PaperFlipbook × 2".into();
                layer(back);
                layer(front);
                match playback::pair_steps(&self.cat, back, front) {
                    Ok(n) => g.frames = n,
                    Err(e) => g.problem = Some(e.to_string()),
                }
            }
            Asset::Movie(_) | Asset::Clip(_) => {
                g.kind = "MP4".into();
                layer(self.cat.movie_path(v).ok().flatten().unwrap_or(v))
            }
            Asset::Flip { keys, .. } => {
                g.kind = "PaperFlipbook".into();
                g.frames = keys.len();
                layer(v)
            }
            Asset::Texture(t, order) => {
                g.kind = t.label();
                g.canvas = (t.w as u32, t.h as u32);
                g.frames = if order.is_empty() { t.slices } else { order.len() };
                layer(v)
            }
            Asset::Sprite(path, _) => {
                g.kind = "PaperSprite".into();
                g.frames = 1;
                layer(path)
            }
            _ => return None,
        }
        Some(g)
    }
    fn export(&self, items: &[(String, String)], out: &Path, task: &Task) -> Result<usize> {
        self.export_with(items, out, &GalleryExport::default(), task)
    }
    fn export_with(&self, items: &[(String, String)], out: &Path, opts: &GalleryExport, task: &Task) -> Result<usize> {
        vnab_core::fsx::create_dir(out)?;
        let mut count = 0;
        for (id, v) in items {
            task.check()?;
            let result = (|| -> Result<()> {
                self.check(id, v)?;
                let mut f = self.still(v, 0, task)?;
                if let Some(bg) = &opts.background {
                    f = vnab_kit::frame::over_background(&f, bg)?
                } else if opts.trim {
                    f = vnab_kit::frame::trimmed(&f)?
                }
                let name: String = stem(v).chars().take(72).map(|c| if c.is_alphanumeric() { c } else { '_' }).collect();
                let hash = v.bytes().fold(0xcbf29ce484222325u64, |a, b| (a ^ b as u64).wrapping_mul(0x100000001b3));
                let png = image::RgbaImage::from_raw(f.width, f.height, f.to_rgba()?).context("RGBA")?;
                let mut buf = std::io::Cursor::new(vec![]);
                png.write_to(&mut buf, image::ImageFormat::Png)?;
                vnab_core::fsx::write(&out.join(format!("{name}_{hash:016x}.png")), buf.get_ref())?;
                Ok(())
            })();
            match result {
                Ok(()) => count += 1,
                Err(e) => {
                    task.check()?;
                    task.warn(Cat::Export, format!("{v}: {e:#}"));
                }
            }
        }
        Ok(count)
    }
}
