use anyhow::{Context, Result, ensure};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;
use std::sync::Arc;
use vnab_core::Task;
use vnab_core::browse::{Frame, Layered};
use vnab_core::engine::{Gallery, GalleryExport, GalleryGroup, GalleryInfo, GalleryItem, GalleryLayer, Shelf};
use vnab_core::log::Cat;

use crate::composite::{self, Layer};
use crate::render::Renderer;
use crate::resources::Resource;

#[derive(Clone)]
enum Picture {
    Page { resource: Resource, page: usize },
    Visual { base: Resource, diff: Option<Resource>, x: i32, y: i32, width: u32, height: u32 },
    Raw(Resource),
}
struct Record {
    group: String,
    picture: Picture,
    label: String,
}
pub struct Library {
    renderer: Arc<Renderer>,
    groups: Vec<GalleryGroup>,
    variants: HashMap<String, Vec<(String, String)>>,
    records: HashMap<String, Record>,
    backgrounds: Vec<(String, String)>,
}

impl Library {
    pub fn build(renderer: Arc<Renderer>, task: &Task) -> Result<Self> {
        let mut out = Self { renderer, groups: Vec::new(), variants: HashMap::new(), records: HashMap::new(), backgrounds: Vec::new() };
        let mut buckets: BTreeMap<(u8, String), Vec<GalleryItem>> = BTreeMap::new();
        let mut used = HashSet::new();
        let mut definitions: BTreeMap<String, Vec<(String, String, Picture)>> = BTreeMap::new();
        let stand = out.renderer.resources.table("stand.dat", task)?;
        task.stage(tr!("整理立绘", "Indexing sprites"), stand.rows.len() as u64);
        for (i, row) in stand.rows.iter().enumerate() {
            task.check()?;
            ensure!(row.len() == 9, "unsupported Stand.dat schema");
            let resource = out.renderer.resources.get(row[5].text()?)?;
            let page = usize::try_from(row[6].int()?)?;
            let spm = out.renderer.spm(&resource, task)?;
            ensure!(page < spm.pages.len(), "invalid stand page {page}");
            for image in &spm.images {
                used.insert(out.renderer.resources.get(image)?.key());
            }
            used.insert(resource.key());
            let expression = spm.anims.iter().find(|a| a.pats.iter().any(|(_, p)| p.contains(&(page as i32)))).map(|a| a.name.as_str()).unwrap_or("");
            let label = if expression.is_empty() { row[1].text()?.to_owned() } else { format!("{} · {expression}", row[1].text()?) };
            definitions.entry(row[5].text()?.into()).or_default().push((format!("stand:{i}"), label, Picture::Page { resource, page }));
            task.advance(1);
        }
        task.end_quiet();
        for (name, variants) in definitions {
            out.add(&mut buckets, Shelf::Sprite, tr!("角色立绘", "Character sprites"), format!("stand:{name}"), name, variants);
        }

        let visual = out.renderer.resources.table("visual.dat", task)?;
        let mut pictures = Vec::new();
        for (i, row) in visual.rows.iter().enumerate() {
            task.check()?;
            ensure!(row.len() == 14, "unsupported Visual.dat schema");
            let base = out.renderer.resources.get(row[8].text()?)?;
            let diff = if row[9].text()?.is_empty() { None } else { Some(out.renderer.resources.get(row[9].text()?)?) };
            used.insert(base.key());
            if let Some(diff) = &diff {
                used.insert(diff.key());
            }
            let label = format!("#{i} {}{}", row[8].text()?, diff.as_ref().map_or_else(String::new, |r| format!(" + {}", r.name())));
            pictures.push((
                format!("visual:{i}"),
                label,
                Picture::Visual {
                    base,
                    diff,
                    x: row[10].int()?,
                    y: row[11].int()?,
                    width: u32::try_from(row[12].int()?)?,
                    height: u32::try_from(row[13].int()?)?,
                },
            ));
        }
        let cg = out.renderer.resources.table("cgmode.dat", task)?;
        let mut listed = HashSet::new();
        for (i, row) in cg.rows.iter().enumerate() {
            let mut variants = Vec::new();
            for cell in row.iter().skip(2) {
                let n = cell.int()?;
                if n < 0 {
                    continue;
                }
                let index = n as usize;
                let picture = pictures.get(index).context("CGMode.dat references invalid Visual row")?.clone();
                variants.push((format!("cg:{i}:{n}"), picture.1, picture.2));
                listed.insert(index);
            }
            if !variants.is_empty() {
                out.add(&mut buckets, Shelf::Cg, tr!("CG 鉴赏", "CG gallery"), format!("cg:{i}"), format!("CG {:03}", i + 1), variants);
            }
        }
        let mut rest: BTreeMap<(bool, String), Vec<_>> = BTreeMap::new();
        for (i, picture) in pictures.into_iter().enumerate() {
            if listed.contains(&i) {
                continue;
            }
            let Picture::Visual { base, .. } = &picture.2 else {
                continue;
            };
            let name = base.name().to_ascii_lowercase();
            let background = name.starts_with("bg_") || name.starts_with("bbg_") || name.starts_with("toilet_") || name.starts_with("btoilet_");
            rest.entry((background, base.name().to_owned())).or_default().push(picture);
        }
        for ((bg, name), variants) in rest {
            if bg {
                out.backgrounds.extend(variants.iter().map(|(k, l, _)| (k.clone(), l.clone())));
            }
            let shelf = if bg { Shelf::Other } else { Shelf::Cg };
            out.add(
                &mut buckets,
                shelf,
                if bg { tr!("背景", "Backgrounds") } else { tr!("其他事件图", "Additional event images") },
                format!("visual:{name}"),
                name,
                variants,
            );
        }

        // Include unreferenced bitmaps and renderable SPM pages, including UI,
        // thumbnails, portraits and source copies from localized/extension packs.
        let archives = out.renderer.resources.archives.clone();
        let mut structural_pages = 0usize;
        for archive in archives {
            let mut raw = Vec::new();
            for (index, e) in archive.entries.iter().enumerate() {
                task.check()?;
                let resource = Resource { archive: archive.clone(), index };
                if used.contains(&resource.key()) {
                    continue;
                }
                let ext = Path::new(&e.name).extension().and_then(|s| s.to_str()).unwrap_or("").to_ascii_lowercase();
                if matches!(ext.as_str(), "png" | "bmp" | "fil") {
                    raw.push((format!("raw:{}", resource.key()), e.name.clone(), Picture::Raw(resource)));
                } else if ext == "spm" {
                    let spm = out.renderer.spm(&resource, task)?;
                    let mut pages = Vec::new();
                    for page in 0..spm.pages.len() {
                        task.check()?;
                        // The file browser retains all layout definitions and
                        // their diagnostics. The gallery lists renderable images.
                        if out.renderer.page_check(&spm, page).is_err() {
                            structural_pages += 1;
                            continue;
                        }
                        pages.push((
                            format!("spm:{}:{page}", resource.key()),
                            format!("{} · {}", e.name, crate::render::page_label(&spm, page)),
                            Picture::Page { resource: resource.clone(), page },
                        ));
                    }
                    let group = format!("spm:{}", resource.key());
                    out.add(&mut buckets, Shelf::Other, tr!("界面与动画", "UI and animation"), group, e.name.clone(), pages);
                }
            }
            if !raw.is_empty() {
                let name = archive.path.file_name().unwrap_or_default().to_string_lossy().into_owned();
                out.add(&mut buckets, Shelf::Other, tr!("原始素材", "Source assets"), format!("raw:{name}"), name, raw);
            }
        }
        if structural_pages > 0 {
            task.info(
                Cat::Read,
                trf!(
                    "{structural_pages} 个布局占位或缺少图集的界面页，可进入原 SPM 查看结构",
                    "{structural_pages} UI pages contain layout placeholders or missing atlases; their definitions are available in the original SPM"
                ),
            );
        }
        out.groups = buckets
            .into_iter()
            .map(|((n, name), items)| GalleryGroup {
                name,
                items,
                shelf: match n {
                    0 => Shelf::Sprite,
                    1 => Shelf::Cg,
                    _ => Shelf::Other,
                },
            })
            .collect();
        Ok(out)
    }
    fn add(
        &mut self, buckets: &mut BTreeMap<(u8, String), Vec<GalleryItem>>, shelf: Shelf, category: &str, group: String, label: String,
        variants: Vec<(String, String, Picture)>,
    ) {
        if variants.is_empty() {
            return;
        }
        let n = match shelf {
            Shelf::Sprite => 0,
            Shelf::Cg => 1,
            Shelf::Other => 2,
        };
        buckets.entry((n, category.into())).or_default().push(GalleryItem::new(group.clone(), label, Some(variants.len())));
        let mut list = Vec::new();
        for (key, label, picture) in variants {
            list.push((key.clone(), label.clone()));
            self.records.insert(key, Record { group: group.clone(), label, picture });
        }
        self.variants.insert(group, list);
    }
    fn record(&self, item: &str, variant: &str) -> Result<&Record> {
        let r = self.records.get(variant).context("unknown gallery variant")?;
        ensure!(r.group == item, "variant does not belong to selected item");
        Ok(r)
    }
    fn layered_record(&self, r: &Record, task: &Task) -> Result<Option<Layered>> {
        match &r.picture {
            Picture::Page { resource, page } => Ok(Some(self.renderer.page(resource, *page, task)?)),
            Picture::Visual { base, diff, x, y, width, height } => {
                let mut layers = vec![Layer { name: base.name().into(), frame: self.renderer.image(base, task)?, x: 0, y: 0 }];
                if let Some(diff) = diff {
                    layers.push(Layer { name: diff.name().into(), frame: self.renderer.image(diff, task)?, x: *x, y: *y });
                }
                Ok(Some(composite::build(*width, *height, layers)?))
            }
            Picture::Raw(_) => Ok(None),
        }
    }
    fn frame(&self, r: &Record, task: &Task) -> Result<Frame> {
        if let Picture::Raw(resource) = &r.picture {
            return Ok(self.renderer.image(resource, task)?.as_ref().clone());
        }
        Ok(self.layered_record(r, task)?.context("missing composite")?.composite)
    }
}
impl Gallery for Library {
    fn index(&self) -> Vec<GalleryGroup> {
        self.groups.clone()
    }
    fn stamp(&self) -> Option<String> {
        Some(format!(
            "nexas-gallery-v4:{}",
            self.renderer.resources.archives.iter().map(|a| format!("{}@{}", a.path.display(), a.stamp)).collect::<Vec<_>>().join("|")
        ))
    }
    fn variants(&self, item: &str) -> Vec<(String, String)> {
        self.variants.get(item).cloned().unwrap_or_default()
    }
    fn render(&self, item: &str, variant: &str, task: &Task) -> Result<Vec<Frame>> {
        Ok(vec![self.frame(self.record(item, variant)?, task)?])
    }
    fn layered(&self, item: &str, variant: &str) -> Result<Option<Layered>> {
        self.layered_record(self.record(item, variant)?, &Task::silent())
    }
    fn backgrounds(&self) -> Vec<(String, String)> {
        self.backgrounds.clone()
    }
    fn background(&self, key: &str) -> Result<Option<Frame>> {
        Ok(Some(self.frame(self.records.get(key).context("unknown background")?, &Task::silent())?))
    }
    fn info(&self, item: &str, variant: &str) -> Option<GalleryInfo> {
        let r = self.record(item, variant).ok()?;
        let (canvas, layers) = match &r.picture {
            Picture::Visual { base, diff, x, y, width, height } => {
                let mut layers = vec![GalleryLayer { name: base.name().into(), source: base.archive.path.display().to_string(), ..Default::default() }];
                if let Some(diff) = diff {
                    layers.push(GalleryLayer {
                        name: diff.name().into(),
                        offset: (*x, *y),
                        source: diff.archive.path.display().to_string(),
                        ..Default::default()
                    });
                }
                ((*width, *height), layers)
            }
            Picture::Page { resource, page } => {
                let spm = self.renderer.spm(resource, &Task::silent()).ok()?;
                let p = spm.pages.get(*page)?;
                let layers = p
                    .chip_rows
                    .iter()
                    .map(|c| GalleryLayer {
                        name: spm.images.get(c.image_no as usize).cloned().unwrap_or_default(),
                        offset: (c.dst[0], c.dst[1]),
                        size: ((c.dst[2] - c.dst[0]).max(0) as u32, (c.dst[3] - c.dst[1]).max(0) as u32),
                        source: resource.archive.path.display().to_string(),
                        ..Default::default()
                    })
                    .collect();
                ((p.width.max(0) as u32, p.height.max(0) as u32), layers)
            }
            Picture::Raw(resource) => {
                ((0, 0), vec![GalleryLayer { name: resource.name().into(), source: resource.archive.path.display().to_string(), ..Default::default() }])
            }
        };
        let problem = match &r.picture {
            Picture::Page { resource, page } => {
                let spm = self.renderer.spm(resource, &Task::silent()).ok()?;
                self.renderer.page_check(&spm, *page).err().map(|e| e.to_string())
            }
            _ => None,
        };
        Some(GalleryInfo { group: r.group.clone(), kind: r.label.clone(), canvas, frames: 1, layers, problem })
    }
    fn export(&self, items: &[(String, String)], out: &Path, task: &Task) -> Result<usize> {
        self.export_with(items, out, &GalleryExport::default(), task)
    }
    fn export_with(&self, items: &[(String, String)], out: &Path, options: &GalleryExport, task: &Task) -> Result<usize> {
        vnab_core::fsx::create_dir(out)?;
        let mut count = 0;
        for (item, variant) in items {
            task.check()?;
            let result = (|| -> Result<()> {
                let mut frame = self.frame(self.record(item, variant)?, task)?;
                if let Some(bg) = &options.background {
                    frame = vnab_kit::frame::over_background(&frame, bg)?;
                } else if options.trim {
                    frame = vnab_kit::frame::trimmed(&frame)?;
                }
                let safe: String = variant.chars().map(|c| if c.is_alphanumeric() || matches!(c, '-' | '_') { c } else { '_' }).collect();
                // Stable digest prevents long raw archive paths becoming invalid filenames.
                let hash = variant.bytes().fold(0xcbf29ce484222325u64, |a, b| (a ^ u64::from(b)).wrapping_mul(0x100000001b3));
                let name = format!("{}_{hash:016x}.png", safe.chars().take(80).collect::<String>());
                let image = image::RgbaImage::from_raw(frame.width, frame.height, frame.to_rgba()?).context("invalid PNG pixels")?;
                let mut data = std::io::Cursor::new(Vec::new());
                image::DynamicImage::ImageRgba8(image).write_to(&mut data, image::ImageFormat::Png)?;
                vnab_core::fsx::write(&out.join(name), data.get_ref())?;
                Ok(())
            })();
            match result {
                Ok(()) => count += 1,
                Err(e) => {
                    task.check()?;
                    task.warn(Cat::Export, format!("{variant} · {e:#}"));
                }
            }
        }
        Ok(count)
    }
}
