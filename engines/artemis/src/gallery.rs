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
/// Literal rows from Amakano3's native `csv.extra_cgmode` declaration.
/// Missing members are retained as evidence, never substituted with another diff.
pub(crate) struct CgDeclarations {
    pub sets: usize,
    pub resources: Vec<String>,
    pub missing: Vec<String>,
}
pub(crate) fn declared_cg(catalog: &Catalog, task: &Task) -> Result<Option<CgDeclarations>> {
    let name = "system/table/list_windows.tbl";
    if catalog.resolve(name).is_err() {
        return Ok(None);
    }
    let bytes = catalog.read(name, task)?;
    ensure!(bytes.len() <= 4 << 20, "CG declaration table exceeds limit");
    let source = std::str::from_utf8(&bytes)?;
    let Some((_, body)) = source.split_once("extra_cgmode={") else { return Ok(None) };
    let mut out = CgDeclarations { sets: 0, resources: Vec::new(), missing: Vec::new() };
    let mut closed = false;
    for line in body.lines() {
        task.check()?;
        let line = line.trim();
        if line.is_empty() || line.starts_with("--") {
            continue;
        }
        if line == "}," || line == "}" {
            closed = true;
            break;
        }
        let (set, rest) = line.split_once("={").context("unsupported CG declaration row")?;
        ensure!(!set.is_empty() && set.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_'), "invalid CG set");
        let row = rest.strip_suffix("},").or_else(|| rest.strip_suffix('}')).context("unterminated CG row")?;
        let mut fields = row.split(',');
        for _ in 0..2 {
            fields.next().context("CG row missing tab/number")?.trim().parse::<u32>()?;
        }
        out.sets += 1;
        ensure!(out.sets <= 4096, "too many CG sets");
        for field in fields {
            let file = field.trim().strip_prefix('"').and_then(|s| s.strip_suffix('"')).context("unsupported CG filename literal")?;
            ensure!(!file.is_empty() && file.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_'), "invalid CG filename");
            // system/extra/cg.lua:503..506 chooses these exact namespaces.
            let base = if file.starts_with("sd") {
                format!("image/sd/{set}/{file}")
            } else if file.starts_with("bg") {
                format!("image/bg/{file}")
            } else {
                format!("image/ev/{set}/{file}")
            };
            // Native cg.lua:513..524 explicitly prefers the IPT over its PNG patch.
            let found = ["ipt", "png", "jpg"].iter().map(|ext| format!("{base}.{ext}")).find(|p| catalog.resolve(p).is_ok());
            if let Some(path) = found {
                out.resources.push(path);
            } else {
                out.missing.push(base);
            }
            ensure!(out.resources.len() + out.missing.len() <= 65536, "too many CG variants");
        }
    }
    ensure!(closed && out.sets > 0, "incomplete CG declaration table");
    Ok(Some(out))
}

pub struct Library {
    pub catalog: Arc<Catalog>,
    groups: Vec<GalleryGroup>,
    assets: BTreeMap<String, bool>,
}
impl Library {
    pub fn open(root: &Path, task: &Task) -> Result<Self> {
        Self::from_catalog(Arc::new(Catalog::open(root, task)?), task)
    }
    pub fn from_catalog(catalog: Arc<Catalog>, task: &Task) -> Result<Self> {
        let declared = declared_cg(&catalog, task)?;
        if let Some(declared) = &declared {
            if !declared.missing.is_empty() {
                task.warn_list(
                    vnab_core::log::Cat::Note,
                    trf!("{} 个鉴赏条目缺少源文件", "{} CG entries have missing source files", declared.missing.len()),
                    &declared.missing,
                );
            }
        }
        let official: HashSet<_> = declared.as_ref().into_iter().flat_map(|d| &d.resources).map(|s| s.to_lowercase()).collect();
        let mut buckets = BTreeMap::<(u8, String), Vec<GalleryItem>>::new();
        let mut assets = BTreeMap::new();
        let mut names: Vec<_> = catalog.names().map(str::to_owned).collect();
        names.sort();
        let mut declarations = HashSet::new();
        for name in &names {
            task.check()?;
            if extension(name) == "ipt" && crate::ipt::is_image(&catalog.read(name, task)?) {
                declarations.insert(name.to_lowercase());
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
            } else if declared.is_some() && (lower.starts_with("image/ev/") || lower.starts_with("image/sd/")) {
                (2, if paired { "CG 原始切片" } else { "未列入鉴赏的事件图像" })
            } else if lower.starts_with("image/ev/") && paired {
                (2, "CG 原始切片")
            } else if lower.starts_with("image/fg/") {
                (0, "立绘 / E-mote")
            } else if lower.starts_with("image/ev/") {
                (1, "CG")
            } else if lower.starts_with("image/bg/") {
                (2, "背景")
            } else {
                (2, "其他图像")
            };
            buckets.entry((shelf, group.into())).or_default().push(GalleryItem::new(
                name.clone(),
                name.rsplit('/').next().unwrap_or(&name),
                if model { None } else { Some(1) },
            ));
            assets.insert(name, model);
        }
        let groups = buckets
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
        Ok(Self { catalog, groups, assets })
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
        Self::preview_catalog(&self.catalog, name, variant, max, task)
    }
    /// Preview a selected resource without rebuilding the gallery index.
    pub fn preview_catalog(catalog: &Catalog, name: &str, variant: &str, max: u32, task: &Task) -> Result<Vec<Frame>> {
        if extension(name) != "psb" {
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
    fn variants(&self, item: &str) -> Vec<(String, String)> {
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
        ensure!(self.assets.contains_key(item), "unknown gallery asset");
        self.preview(item, variant, 1920, task)
    }
    fn thumb(&self, item: &str, variant: &str, max: u32) -> Result<Option<Frame>> {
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
        Ok(self.catalog.render(key, &Task::silent())?.into_iter().next())
    }
    fn export(&self, items: &[(String, String)], out: &Path, task: &Task) -> Result<usize> {
        let mut count = 0;
        for (i, (name, variant)) in items.iter().enumerate() {
            task.check()?;
            let frame = if self.assets.get(name) == Some(&true) {
                self.thumb(name, variant, 8192)?.context("empty model")?
            } else {
                self.catalog.render(name, task)?.into_iter().next().context("empty image")?
            };
            frame.check()?;
            let rgba = image::RgbaImage::from_raw(frame.width, frame.height, frame.pixels).context("invalid RGBA")?;
            vnab_core::fsx::write_atomic_with(&out.join(format!("{i:05}.png")), |f| {
                image::DynamicImage::ImageRgba8(rgba).write_to(f, image::ImageFormat::Png)?;
                Ok(())
            })?;
            count += 1;
        }
        Ok(count)
    }
}
