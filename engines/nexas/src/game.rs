use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result};
use vnab_core::Task;
use vnab_core::browse::{Body, Content, Edit, EngineLoc, EngineSettings, Item, ItemKind, Loc, Tag, Tool, prop};
use vnab_core::engine::{Engine, Game};

use crate::archive::{self, Archive};
use crate::preview;

pub struct Browser {
    root: PathBuf,
    archives: Mutex<HashMap<PathBuf, Arc<Archive>>>,
    renderer: Mutex<Option<Arc<crate::render::Renderer>>>,
    gallery: Mutex<Option<Arc<crate::gallery::Library>>>,
}

struct Member {
    archive: Arc<Archive>,
    index: usize,
    root: Arc<Path>,
    page: Option<usize>,
}

impl EngineLoc for Member {
    fn key(&self) -> String {
        format!("nexas:{}::{}::{:?}", self.archive.path.display(), self.index, self.page)
    }
    fn cache_key(&self) -> String {
        format!("{}@{}", self.key(), self.archive.stamp)
    }
    fn name(&self) -> String {
        format!("{}\\{}", self.archive.path.display(), self.file_name())
    }
    fn file_name(&self) -> String {
        self.archive.entries[self.index].name.clone()
    }
    fn is_container(&self) -> bool {
        self.page.is_none() && self.file_name().to_ascii_lowercase().ends_with(".spm")
    }
    fn game_root(&self) -> Option<PathBuf> {
        Some(self.root.to_path_buf())
    }
    fn read(&self) -> Result<Vec<u8>> {
        self.archive.read(self.index)
    }
    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}

impl Browser {
    pub fn new(root: &Path) -> Self {
        Self { root: root.into(), archives: Mutex::new(HashMap::new()), renderer: Mutex::new(None), gallery: Mutex::new(None) }
    }

    fn renderer(&self, task: &Task) -> Result<Arc<crate::render::Renderer>> {
        let mut cache = self.renderer.lock().map_err(|_| anyhow::anyhow!("renderer cache lock poisoned"))?;
        if let Some(renderer) = cache.as_ref() {
            return Ok(renderer.clone());
        }
        let resources = crate::resources::Resources::open(&self.root, task, |p| self.archive(p))?;
        let renderer = Arc::new(crate::render::Renderer::new(resources));
        *cache = Some(renderer.clone());
        Ok(renderer)
    }

    fn archive(&self, path: &Path) -> Result<Arc<Archive>> {
        let mut cache = self.archives.lock().map_err(|_| anyhow::anyhow!("PAC cache lock poisoned"))?;
        if let Some(found) = cache.get(path) {
            return Ok(found.clone());
        }
        let archive = Arc::new(Archive::open(path)?);
        cache.insert(path.to_owned(), archive.clone());
        Ok(archive)
    }

    fn directory(&self, dir: &Path) -> Result<Vec<Item>> {
        let mut items = Vec::new();
        for ent in std::fs::read_dir(dir)? {
            let ent = ent?;
            let path = ent.path();
            let meta = ent.metadata()?;
            let name = ent.file_name().to_string_lossy().into_owned();
            let count = if meta.is_file() { archive::probe(&path).map(|n| n as usize) } else { None };
            let kind = if meta.is_dir() {
                ItemKind::Dir
            } else if count.is_some() {
                ItemKind::Archive
            } else {
                ItemKind::File
            };
            items.push(Item { tag: Tag::media(preview::media(&name)), name, kind, size: meta.len(), count, time: 0, loc: Loc::Path(path) });
        }
        items.sort_by(|a, b| (a.kind == ItemKind::File, &a.name).cmp(&(b.kind == ItemKind::File, &b.name)));
        Ok(items)
    }
}

impl Game for Browser {
    fn root(&self) -> &Path {
        &self.root
    }
    fn engine(&self) -> &'static dyn Engine {
        &crate::Nexas
    }
    fn is_archive(&self, path: &Path) -> bool {
        archive::probe(path).is_some()
    }
    fn tools(&self, _: &EngineSettings) -> Vec<Tool> {
        Vec::new()
    }
    fn rebuild(&self, _: &Edit, _: &str, _: &EngineSettings, _: &Task) -> Result<String> {
        anyhow::bail!("{}", tr!("NeXAS 预览为只读", "NeXAS preview is read-only"))
    }
    fn children(&self, loc: &Loc, settings: &EngineSettings) -> Result<Vec<Item>> {
        self.children_task(loc, settings, &Task::silent())
    }

    fn children_task(&self, loc: &Loc, _: &EngineSettings, task: &Task) -> Result<Vec<Item>> {
        task.check()?;
        if let Some(member) = loc.engine::<Member>() {
            if !member.is_container() {
                return Ok(Vec::new());
            }
            let renderer = self.renderer(task)?;
            let resource = crate::resources::Resource { archive: member.archive.clone(), index: member.index };
            let spm = renderer.spm(&resource, task)?;
            return Ok(spm
                .pages
                .iter()
                .enumerate()
                .map(|(page, p)| Item {
                    name: format!(
                        "{} · {}",
                        crate::render::page_label(&spm, page),
                        if p.chip_rows.is_empty() { tr!("布局占位", "Layout placeholder").into() } else { format!("{}×{}", p.width, p.height) }
                    ),
                    kind: ItemKind::File,
                    size: 0,
                    count: None,
                    time: 0,
                    loc: Loc::Engine(Arc::new(Member { archive: member.archive.clone(), index: member.index, root: member.root.clone(), page: Some(page) })),
                    tag: Tag::media(if p.chip_rows.is_empty() { vnab_core::browse::Media::Data } else { vnab_core::browse::Media::Image }),
                })
                .collect());
        }
        let Loc::Path(path) = loc else { return Ok(Vec::new()) };
        if path.is_dir() {
            return self.directory(path);
        }
        task.detail(loc.file_name());
        let archive = self.archive(path)?;
        task.stage(tr!("读取封包索引", "Reading archive index"), archive.entries.len() as u64);
        let root = Arc::<Path>::from(self.root.as_path());
        let mut items = Vec::with_capacity(archive.entries.len());
        for (index, e) in archive.entries.iter().enumerate() {
            task.check()?;
            items.push(Item {
                name: e.name.clone(),
                kind: ItemKind::File,
                size: e.size.into(),
                count: None,
                time: 0,
                loc: Loc::Engine(Arc::new(Member { archive: archive.clone(), index, root: root.clone(), page: None })),
                tag: Tag::media(preview::media(&e.name)),
            });
            task.advance(1);
        }
        items.sort_by(|a, b| a.name.cmp(&b.name));
        task.end_quiet();
        Ok(items)
    }
    fn load(&self, loc: &Loc, _: &EngineSettings, task: &Task) -> Result<Content> {
        task.check()?;
        let mut content = Content {
            key: loc.key(),
            name: loc.file_name(),
            bytes: Arc::default(),
            notes: Vec::new(),
            info: String::new(),
            body: Body::Info(Vec::new()),
            edit: None,
            merged: None,
            diff: None,
            inspect: None,
        };
        if let Loc::Path(path) = loc {
            if path.is_dir() {
                return Ok(content);
            }
            if preview::media(&content.name) == vnab_core::browse::Media::Video {
                content.info = "WMV".into();
                content.body = Body::Video(vnab_core::browse::MovieSource::File(path.clone()));
                return Ok(content);
            }
            if let Some(n) = archive::probe(path) {
                content.info = trf!("NeXAS PAC · {n} 项", "NeXAS PAC · {n} entries");
                return Ok(content);
            }
            if std::fs::metadata(path)?.len() > 512 << 20 {
                content.info = vnab_core::log::size(std::fs::metadata(path)?.len());
                return Ok(content);
            }
        } else {
            let m = loc.engine::<Member>().context("invalid NeXAS location")?;
            let e = &m.archive.entries[m.index];
            content.notes = vec![
                prop(tr!("封包", "Archive"), m.archive.path.file_name().unwrap_or_default().to_string_lossy()),
                prop(tr!("偏移", "Offset"), format!("0x{:X}", e.offset)),
                prop(tr!("存储长度", "Stored size"), e.stored),
                prop(tr!("原始长度", "Original size"), e.size),
            ];
            if preview::media(&content.name) == vnab_core::browse::Media::Video {
                content.info = "WMV".into();
                content.body = Body::Video(crate::movie::source(&m.archive, m.index)?);
                return Ok(content);
            }
            if m.file_name().to_ascii_lowercase().ends_with(".spm") {
                let renderer = self.renderer(task)?;
                let resource = crate::resources::Resource { archive: m.archive.clone(), index: m.index };
                let spm = renderer.spm(&resource, task)?;
                let page = m.page.or_else(|| spm.pages.iter().enumerate().find(|(i, _)| renderer.page_check(&spm, *i).is_ok()).map(|(i, _)| i));
                let empty = spm.pages.iter().filter(|p| p.chip_rows.is_empty()).count();
                content.info = trf!("SPM · {} 页 · {} 个布局占位", "SPM · {} pages · {} layout placeholders", spm.pages.len(), empty);
                content.bytes = Arc::new(m.read()?);
                let Some(page) = page else {
                    content.body = renderer.overview(&spm, None);
                    return Ok(content);
                };
                content.notes.push(prop(tr!("当前页", "Current page"), crate::render::page_label(&spm, page)));
                content.body = match renderer.page(&resource, page, task) {
                    Ok(layered) => Body::Layered(layered),
                    Err(e) => {
                        task.check()?;
                        if !spm.pages.get(page).is_some_and(|p| p.chip_rows.is_empty()) {
                            content.notes.push(format!("{e:#}"));
                        }
                        renderer.overview(&spm, Some(page))
                    }
                };
                return Ok(content);
            }
        }
        let bytes = Arc::new(match loc.engine::<Member>() {
            Some(member) => member.archive.read_task(member.index, task)?,
            None => loc.read()?,
        });
        task.check()?;
        let (info, body) = preview::decode(&content.name, &bytes)?;
        content.info = info;
        content.body = body;
        content.bytes = bytes;
        Ok(content)
    }

    fn gallery(&self, _: &EngineSettings, task: &Task) -> Result<Option<Arc<dyn vnab_core::engine::Gallery>>> {
        let mut cache = self.gallery.lock().map_err(|_| anyhow::anyhow!("gallery cache lock poisoned"))?;
        if let Some(gallery) = cache.as_ref() {
            return Ok(Some(gallery.clone()));
        }
        let gallery = Arc::new(crate::gallery::Library::build(self.renderer(task)?, task)?);
        *cache = Some(gallery.clone());
        Ok(Some(gallery))
    }
}
