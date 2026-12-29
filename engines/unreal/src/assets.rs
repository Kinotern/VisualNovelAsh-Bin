//! Typed package catalogue. Index only the header and small declarations, never texture bodies.
use crate::{
    game::Store,
    read::{Reader, u},
    texture::Texture,
    zen::Package,
};
use anyhow::{Context, Result, ensure};
use std::collections::{BTreeMap, BTreeSet};
use vnab_core::{
    Task,
    browse::{Body, Media, Table},
    log::Cat,
};

pub enum Asset {
    Mouth(crate::mouth::Mouth),
    Texture(Texture, Vec<usize>),
    Sprite(String, (u32, u32)),
    Flip { fps: Option<f64>, keys: Vec<(String, u32)> },
    Clip(String),
    Pair(String, String),
    Movie(String),
    Text,
    Script,
    Sound,
    Sequence { steps: usize },
    Object(String),
}
impl Asset {
    pub fn tag(&self) -> Media {
        match self {
            Self::Mouth(_) | Self::Texture(..) | Self::Sprite(..) | Self::Pair(..) | Self::Flip { .. } => Media::Image,
            Self::Movie(_) | Self::Clip(_) => Media::Video,
            Self::Script => Media::Script,
            Self::Sound => Media::Audio,
            _ => Media::Data,
        }
    }
}
#[derive(Default)]
pub struct Catalog {
    pub assets: BTreeMap<String, Asset>,
    pub scenes: BTreeSet<String>,
    pub translations: BTreeMap<String, String>,
}
impl Catalog {
    pub fn scan(store: &Store, task: &Task) -> Result<Self> {
        let mut catalog = Self::default();
        let paths: Vec<_> = store.files.keys().filter(|k| k.ends_with(".uasset")).collect();
        task.stage(tr!("读取虚幻引擎资源", "Reading Unreal assets"), paths.len() as u64);
        let mut failures = vec![];
        for key in paths {
            task.check()?;
            match catalog.parse(store, key) {
                Ok(asset) => {
                    catalog.assets.insert(key.clone(), asset);
                }
                Err(e) => failures.push(format!("{key}: {e:#}")),
            }
            task.advance(1);
        }
        task.end_quiet();
        if !failures.is_empty() {
            task.warn_list(Cat::Read, format!("Unreal: {} unsupported assets", failures.len()), &failures);
        }
        Ok(catalog)
    }
    fn parse(&mut self, store: &Store, key: &str) -> Result<Asset> {
        let mut x = store.get(key, 4096)?;
        let header = u(&x, 4)?;
        if header.saturating_add(1024) > x.len() && store.files[key].1.size > x.len() {
            ensure!(header <= 16 << 20);
            x = store.get(key, header + 1024)?;
        }
        let mut pkg = Package::parse(&x, &store.classes)?;
        let bacchus = key.starts_with("Bacchus/");
        if pkg.has("Texture2D") || pkg.has("Texture2DArray") {
            if !pkg.has_bulk() && pkg.has("Texture2DArray") {
                return Ok(Asset::Object("Texture2DArray (empty)".into()));
            }
            let t = Texture::parse(&pkg, &x)?;
            let mut order = vec![];
            if let Ok(e) = pkg.export("BCS_TextureArrayFrameMap") {
                let mut r = Reader(e.data(&x)?);
                ensure!(r.take(2)? == [0, 3]);
                for _ in 0..r.count(10000)? {
                    order.push(r.count(t.slices - 1)?)
                }
            }
            return Ok(Asset::Texture(t, order));
        }
        if pkg.has("SoundWave") && pkg.names.iter().any(|s| s == "BINKA") && pkg.has_bulk() {
            return Ok(Asset::Sound);
        }
        if pkg.has("FileMediaSource") {
            return Ok(Asset::Movie(pkg.movie(&x)?));
        }
        if bacchus
            && (pkg.has("CBS_ScriptAsset")
                || pkg.has("LocalizeTextData")
                || pkg.has("BCS_FamMouthDataAsset")
                || pkg.has("PaperFlipbook")
                || pkg.has("PaperSprite"))
            && store.files[key].1.size > x.len()
        {
            x = store.get(key, 16 << 20)?;
            pkg = Package::parse(&x, &store.classes)?;
        }
        if bacchus && pkg.has("BCS_FamMouthDataAsset") {
            let variants = crate::mouth::Mouth::parse(&pkg, &x)?;
            for (key, m) in variants {
                self.assets.insert(key, Asset::Mouth(m));
            }
        }
        if bacchus && pkg.has("PaperSprite") {
            let data = pkg.export("PaperSprite")?.data(&x)?;
            let mut r = Reader(data);
            let skip = match r.take(6)? {
                [2, 6, 3, 4, 1, 3] => 0,
                [2, 6, 130, 4, 2, 3] => 1,
                _ => anyhow::bail!("unsupported PaperSprite"),
            };
            r.take(skip)?;
            let mut dimension = || -> Result<u32> {
                let n = f64::from_bits(r.int(8)? as u64);
                ensure!((1.0..=32768.0).contains(&n));
                Ok(n as u32)
            };
            let canvas = (dimension()?, dimension()?);
            let texture = pkg.reference(r.next()? as i32)?;
            return Ok(Asset::Sprite(texture.to_owned(), canvas));
        }
        if bacchus && pkg.has("PaperFlipbook") {
            let mut r = Reader(pkg.export("PaperFlipbook")?.data(&x)?);
            let fps = match r.take(2)? {
                [0, 5 | 7 | 9] => {
                    let rate = f32::from_bits(r.next()? as u32);
                    ensure!((0.1..=240.).contains(&rate));
                    Some(rate as f64)
                }
                [1, 3] => None,
                _ => anyhow::bail!("unknown Flipbook schema"),
            };
            let mut keys = Vec::new();
            for _ in 0..r.count(10000)? {
                ensure!(r.take(2)? == [0, 5]);
                let path = pkg.reference(r.next()? as i32)?.to_owned();
                let ticks = r.count(36000)?;
                ensure!(ticks > 0);
                keys.push((path, ticks as u32));
            }
            ensure!(!keys.is_empty());
            return Ok(Asset::Flip { fps, keys });
        }
        if bacchus && pkg.has("BCS_FamAnimationDataAsset") {
            let media: Vec<_> = pkg.imports.iter().filter(|s| s.starts_with("Bacchus/Movie/")).collect();
            if let [movie] = media.as_slice() {
                return Ok(Asset::Clip((*movie).clone()));
            }
            ensure!(media.is_empty());
            let paths: Vec<_> = pkg.paths().filter(|s| s.rsplit('/').next().is_some_and(|n| n.starts_with("PF_") || n.starts_with("FP_"))).collect();
            ensure!(paths.len() == 2, "expected a single layer pair");
            let layer = |role: &str| paths.iter().find(|s| s.rsplit('/').next().is_some_and(|n| n.contains(role))).cloned().context("missing layer");
            let (back, front) = (layer("_BACK")?, layer("_FRONT")?);
            ensure!(back != front);
            return Ok(Asset::Pair(back, front));
        }
        if bacchus && pkg.has("LocalizeTextData") {
            let (langs, rows) = localize(&pkg, &x)?;
            let zh = langs.iter().position(|l| l.eq_ignore_ascii_case("zh-hans")).unwrap_or(0);
            for cells in rows {
                self.translations.insert(cells[0].clone(), cells[zh + 1].clone());
            }
            return Ok(Asset::Text);
        }
        if matches!(key, crate::sequence::PUKE | crate::sequence::GLASS) && pkg.has("LevelSequence") {
            let data = store.get(key, 8 << 20)?;
            if let Ok(scene) = crate::timeline::Scene::new(&pkg, &data) {
                let step = scene.rate / scene.fps.min(30);
                return Ok(Asset::Sequence { steps: ((scene.end + step - 1) / step) as usize });
            }
        }
        if bacchus && pkg.has("CBS_ScriptAsset") {
            self.scenes.extend(pkg.exports.iter().filter(|e| e.class != "BCS_ChobiCommand_PlaySequence").filter_map(|e| pkg.command(e, &x)));
            return Ok(Asset::Script);
        }
        Ok(Asset::Object(pkg.exports.iter().map(|e| e.class.as_str()).take(4).collect::<Vec<_>>().join(" · ")))
    }
    // Only expose a bulk file as an image if this exact package declares its
    // highest mip in the external data. SoundWave and mesh bulk stay distinct.
    pub fn bulk_texture(&self, key: &str) -> Option<&str> {
        let parent = format!("{}.uasset", key.strip_suffix(".ubulk")?);
        let (name, Asset::Texture(t, _)) = self.assets.get_key_value(&parent)? else { return None };
        t.external.then_some(name.as_str())
    }
    pub fn sound_owner<'a>(&'a self, key: &str) -> Option<&'a str> {
        let parent;
        let path = if let Some(stem) = key.strip_suffix(".ubulk") {
            parent = format!("{stem}.uasset");
            parent.as_str()
        } else {
            key
        };
        let (name, Asset::Sound) = self.assets.get_key_value(path)? else { return None };
        Some(name.as_str())
    }
    pub fn item(&self, key: &str) -> Result<&Asset> {
        self.assets.get(key).with_context(|| format!("unknown asset {key}"))
    }
    pub fn movie_path<'a>(&'a self, key: &str) -> Result<Option<&'a str>> {
        let a = self.item(key)?;
        let target = if let Asset::Clip(path) = a { self.item(path)? } else { a };
        Ok(if let Asset::Movie(path) = target { Some(path) } else { None })
    }
    pub fn details(&self, pkg: &Package, x: &[u8]) -> Result<Body> {
        if pkg.has("LocalizeTextData") {
            let (mut languages, rows) = localize(pkg, x)?;
            languages.insert(0, "ID".into());
            let lines = rows.iter().map(|cells| cells.join("\t")).collect();
            return Ok(Body::text(lines, Some(Table::grid(languages, rows.into_iter().enumerate().collect()))));
        }
        let mut lines = Vec::new();
        if pkg.has("TimelineTemplate") || pkg.has("CurveVector") || pkg.has("CurveFloat") {
            match crate::blueprint::describe(pkg, x) {
                Ok(summary) => lines.extend(summary),
                Err(e) => lines.push(format!("Timeline · {e:#}")),
            }
        }
        if let Ok(script) = pkg.export("CBS_ScriptAsset") {
            match crate::timeline::script(script.data(x)?) {
                Ok(src) => lines.extend(src.lines().map(str::to_owned)),
                Err(err) => lines.push(format!("CBS · {err:#}")),
            }
            lines.push(String::new());
        }
        for (i, e) in pkg.exports.iter().enumerate() {
            let class = e.class.strip_prefix("BCS_ChobiCommand_").or_else(|| e.class.strip_prefix("CBS_Command_")).unwrap_or(&e.class);
            let mut label = format!("#{}  {class}", i + 1);
            if !e.class.contains("Command_") {
                label.push_str(&format!("  {}  ·  0x{:X} + {} B", pkg.export_name(e), e.offset, e.len));
            }
            if let Some(target) = pkg.command(e, x) {
                label.push_str(&format!(" → {target}"));
            }
            if class == "SoundWave"
                && pkg.names.iter().any(|s| s == "BINKA")
                && let Some((channels, rate)) = sound_header(e.data(x)?)
            {
                label.push_str(&format!(" · BINKA · {rate} Hz · {channels} ch"));
            }
            if class.contains("Dialogue") {
                for word in e.data(x)?.split(|b| !b.is_ascii_graphic()) {
                    if let Ok(k) = std::str::from_utf8(word)
                        && let Some(text) = self.translations.get(k)
                    {
                        label.push_str(&format!("  [{k}] {text}"));
                    }
                }
            }
            lines.push(label);
        }
        lines.extend(pkg.imports.iter().map(|s| format!("↳ {s}")));
        Ok(Body::text(lines, None))
    }
}
// The streamed continuation begins with SEEK. Read metadata only from the
// inline header in the owning export, not from the raw continuation bytes.
pub fn sound_header(data: &[u8]) -> Option<(u8, usize)> {
    let at = data.windows(5).position(|s| s == b"ABEU\x01")?;
    let channels = *data.get(at + 5)?;
    let rate = u(data, at + 8).ok()?;
    ((1..=8).contains(&channels) && (8000..=192000).contains(&rate)).then_some((channels, rate))
}
fn localize(pkg: &Package, x: &[u8]) -> Result<(Vec<String>, Vec<Vec<String>>)> {
    let mut r = Reader(pkg.export("LocalizeTextData")?.data(x)?);
    ensure!(r.take(2)? == [1, 5]);
    let langs = (0..r.count(128)?).map(|_| r.string()).collect::<Result<Vec<_>>>()?;
    ensure!(!langs.is_empty());
    let mut rows = Vec::new();
    for _ in 0..r.count(100000)? {
        r.take(2)?;
        let mut cells = vec![r.string()?];
        ensure!(r.next()? == langs.len());
        for _ in &langs {
            cells.push(r.string()?);
        }
        rows.push(cells);
    }
    Ok((langs, rows))
}
