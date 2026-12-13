use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use crate::catalog::Catalog;
use anyhow::{Context, Result};
use vnab_core::{
    Task,
    browse::{Body, Content, Edit, EngineLoc, EngineSettings, Item, ItemKind, Loc, Tag, Tool, prop, setting_str},
    engine::{Engine, Gallery, Game},
};

pub struct Browser {
    root: PathBuf,
    catalog: Mutex<Option<Arc<Catalog>>>,
    galleries: Mutex<HashMap<String, Arc<crate::gallery::Library>>>,
}

struct Member {
    catalog: Arc<Catalog>,
    asset: usize,
}
struct Folder {
    catalog: Arc<Catalog>,
    pack: usize,
    prefix: String,
}

impl EngineLoc for Member {
    fn key(&self) -> String {
        let a = &self.catalog.assets[self.asset];
        format!("bke:{}:{:08X}", self.catalog.packs[a.pack].path.display(), self.catalog.packs[a.pack].entries[a.index].hash)
    }
    fn cache_key(&self) -> String {
        format!("{}@{}", self.key(), self.catalog.stamp)
    }
    fn name(&self) -> String {
        let a = &self.catalog.assets[self.asset];
        format!("{}\\{}", self.catalog.packs[a.pack].path.display(), a.label(&self.catalog))
    }
    fn file_name(&self) -> String {
        self.catalog.assets[self.asset].label(&self.catalog).rsplit('/').next().unwrap_or_default().to_owned()
    }
    fn is_container(&self) -> bool {
        false
    }
    fn game_root(&self) -> Option<PathBuf> {
        Some(self.catalog.root.clone())
    }
    fn read(&self) -> Result<Vec<u8>> {
        self.catalog.read(self.asset, &Task::silent())
    }
    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}

impl EngineLoc for Folder {
    fn key(&self) -> String {
        format!("bke-dir:{}:{}", self.catalog.packs[self.pack].path.display(), self.prefix)
    }
    fn name(&self) -> String {
        format!("{}\\{}", self.catalog.packs[self.pack].path.display(), self.prefix)
    }
    fn file_name(&self) -> String {
        self.prefix.trim_end_matches('/').rsplit('/').next().unwrap_or_default().to_owned()
    }
    fn is_container(&self) -> bool {
        true
    }
    fn game_root(&self) -> Option<PathBuf> {
        Some(self.catalog.root.clone())
    }
    fn read(&self) -> Result<Vec<u8>> {
        anyhow::bail!("BKARC virtual folder has no raw bytes")
    }
    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}

impl Browser {
    pub fn new(root: &Path) -> Self {
        let dir = if root.is_file() { root.parent().unwrap_or(root) } else { root };
        Self { root: dir.into(), catalog: Mutex::new(None), galleries: Mutex::new(HashMap::new()) }
    }
    fn catalog(&self, task: &Task) -> Result<Arc<Catalog>> {
        let mut cache = self.catalog.lock().map_err(|_| anyhow::anyhow!("BKEngine catalog lock poisoned"))?;
        if let Some(c) = cache.as_ref() {
            return Ok(c.clone());
        }
        let c = Arc::new(Catalog::open(&self.root, task)?);
        *cache = Some(c.clone());
        Ok(c)
    }
    fn members(catalog: Arc<Catalog>, pack: usize, prefix: &str, task: &Task) -> Result<Vec<Item>> {
        let mut dirs = BTreeMap::<String, usize>::new();
        let mut items = Vec::new();
        for (asset, a) in catalog.assets.iter().enumerate() {
            task.check()?;
            if a.pack != pack {
                continue;
            }
            let label = a.label(&catalog);
            let Some(tail) = label.strip_prefix(prefix) else {
                continue;
            };
            if let Some((dir, _)) = tail.split_once('/') {
                *dirs.entry(dir.into()).or_default() += 1;
            } else {
                items.push(Item {
                    name: tail.into(),
                    kind: ItemKind::File,
                    size: catalog.packs[pack].entries[a.index].size.into(),
                    count: None,
                    time: 0,
                    loc: Loc::Engine(Arc::new(Member { catalog: catalog.clone(), asset })),
                    tag: Tag::media(a.kind.media()).hashed(a.name.is_none()),
                });
            }
        }
        for (name, count) in dirs {
            items.push(Item {
                name: name.clone(),
                kind: ItemKind::Dir,
                size: 0,
                count: Some(count),
                time: 0,
                loc: Loc::Engine(Arc::new(Folder { catalog: catalog.clone(), pack, prefix: format!("{prefix}{name}/") })),
                tag: Tag::default(),
            });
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
        &crate::Bke
    }
    fn is_archive(&self, path: &Path) -> bool {
        crate::archive::probe(path)
    }
    fn tools(&self, _: &EngineSettings) -> Vec<Tool> {
        Vec::new()
    }
    fn rebuild(&self, _: &Edit, _: &str, _: &EngineSettings, _: &Task) -> Result<String> {
        anyhow::bail!("{}", tr!("BKEngine 暂不支持回编", "BKEngine rebuilding is not supported yet"))
    }
    fn children(&self, loc: &Loc, settings: &EngineSettings) -> Result<Vec<Item>> {
        self.children_task(loc, settings, &Task::silent())
    }
    fn children_task(&self, loc: &Loc, _: &EngineSettings, task: &Task) -> Result<Vec<Item>> {
        task.check()?;
        if let Some(folder) = loc.engine::<Folder>() {
            return Self::members(folder.catalog.clone(), folder.pack, &folder.prefix, task);
        }
        let Loc::Path(path) = loc else {
            return Ok(Vec::new());
        };
        if path.is_dir() {
            let mut items = Vec::new();
            for ent in std::fs::read_dir(path)? {
                task.check()?;
                let ent = ent?;
                let p = ent.path();
                let meta = ent.metadata()?;
                let kind = if meta.is_dir() {
                    ItemKind::Dir
                } else if crate::archive::probe(&p) {
                    ItemKind::Archive
                } else {
                    ItemKind::File
                };
                items.push(Item {
                    name: ent.file_name().to_string_lossy().into_owned(),
                    kind,
                    size: meta.len(),
                    count: None,
                    time: 0,
                    loc: Loc::Path(p),
                    tag: Tag::default(),
                });
            }
            items.sort_by(|a, b| (a.kind == ItemKind::File, &a.name).cmp(&(b.kind == ItemKind::File, &b.name)));
            return Ok(items);
        }
        if !crate::archive::probe(path) {
            return Ok(Vec::new());
        }
        let catalog = self.catalog(task)?;
        let pack = catalog.packs.iter().position(|p| p.path == *path).context("archive is outside the BKEngine game root")?;
        Self::members(catalog, pack, "", task)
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
        if loc.engine::<Folder>().is_some() {
            return Ok(content);
        }
        if let Loc::Path(path) = loc {
            if path.is_dir() {
                return Ok(content);
            }
            if crate::archive::probe(path) {
                content.info = "BKARC 2.1".into();
                return Ok(content);
            }
            anyhow::ensure!(std::fs::metadata(path)?.len() <= 512 << 20, "file exceeds 512 MiB");
        }
        let (bytes, kind) = if let Some(m) = loc.engine::<Member>() {
            let a = &m.catalog.assets[m.asset];
            let pack = &m.catalog.packs[a.pack];
            let e = &pack.entries[a.index];
            content.notes = vec![
                prop(tr!("封包", "Archive"), pack.path.display()),
                prop(tr!("名称哈希", "Name hash"), format!("{:08X}", e.hash)),
                prop(tr!("偏移", "Offset"), format!("0x{:X}", e.offset)),
                prop(tr!("原始长度", "Original size"), e.size),
                prop(tr!("存储长度", "Stored size"), e.stored),
            ];
            if let Some(script) = m.catalog.scripts.get(&m.asset) {
                content.notes.extend([
                    prop(tr!("BKC 头字段", "BKC header field"), script.field),
                    prop(tr!("指令字节数", "Bytecode bytes"), script.code_len),
                    prop(tr!("附加段长度", "Extra section bytes"), script.extra_len),
                ]);
            }
            if let Some(candidates) = m.catalog.names.matches.get(&e.hash) {
                content.notes.push(prop(tr!("匹配路径", "Matched paths"), candidates.iter().cloned().collect::<Vec<_>>().join("\n")));
            }
            (m.catalog.read(m.asset, task)?, a.kind)
        } else {
            let bytes = loc.read()?;
            let k = crate::format::Kind::sniff(&bytes);
            (bytes, k)
        };
        content.bytes = Arc::new(bytes);
        (content.info, content.body) = crate::format::decode(kind, &content.bytes)?;
        Ok(content)
    }
    fn gallery(&self, settings: &EngineSettings, task: &Task) -> Result<Option<Arc<dyn Gallery>>> {
        let catalog = self.catalog(task)?;
        let requested = setting_str(settings, "gallery_language", "auto");
        let (language, _) = catalog.selection(requested)?;
        let mut cache = self.galleries.lock().map_err(|_| anyhow::anyhow!("BKEngine gallery lock poisoned"))?;
        if let Some(g) = cache.get(&language) {
            return Ok(Some(g.clone()));
        }
        let gallery = Arc::new(crate::gallery::Library::build(catalog, requested, task)?);
        cache.insert(language, gallery.clone());
        Ok(Some(gallery))
    }
}
