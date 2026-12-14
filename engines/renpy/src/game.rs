use crate::{
    archive::{Archive, probe},
    catalog::{Asset, Source, extension},
};
use anyhow::{Context, Result};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use std::{
    collections::BTreeMap,
    io::Read,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};
use vnab_core::{
    Task,
    browse::{Body, Content, Edit, EngineLoc, EngineSettings, Item, ItemKind, Loc, Media, Tag, Tool, prop},
    engine::{Engine, Gallery, Game},
};

pub struct Browser {
    root: PathBuf,
    packs: Mutex<BTreeMap<PathBuf, Arc<Archive>>>,
    gallery: Mutex<Option<Arc<crate::gallery::Library>>>,
}
struct Node {
    pack: Arc<Archive>,
    entry: Option<usize>,
    prefix: String,
    root: PathBuf,
}
impl EngineLoc for Node {
    fn key(&self) -> String {
        format!("renpy:{}:{}", self.pack.path.display(), self.entry.map_or_else(|| self.prefix.clone(), |i| self.pack.entries[i].name.clone()))
    }
    fn name(&self) -> String {
        self.key()
    }
    fn file_name(&self) -> String {
        self.entry.map_or_else(
            || self.prefix.trim_end_matches('/').rsplit('/').next().unwrap_or_default().into(),
            |i| self.pack.entries[i].name.rsplit('/').next().unwrap_or_default().into(),
        )
    }
    fn is_container(&self) -> bool {
        self.entry.is_none()
    }
    fn game_root(&self) -> Option<PathBuf> {
        Some(self.root.clone())
    }
    fn read(&self) -> Result<Vec<u8>> {
        self.pack.read(self.entry.context("RenPy folder has no bytes")?, &Task::silent())
    }
    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}
pub fn media(name: &str) -> Media {
    if crate::catalog::picture(name) {
        Media::Image
    } else if crate::catalog::video(name) {
        Media::Video
    } else if crate::catalog::audio(name) {
        Media::Audio
    } else if matches!(extension(name).as_str(), "rpyc" | "rpymc") {
        Media::Script
    } else if matches!(extension(name).as_str(), "rpy" | "rpym" | "txt" | "json") {
        Media::Text
    } else {
        Media::Binary
    }
}
pub fn media_from_bytes(name: &str, bytes: &[u8]) -> Media {
    let known = media(name);
    if known != Media::Binary {
        return known;
    }
    if crate::catalog::image_magic(bytes) {
        Media::Image
    } else if crate::catalog::audio_magic(bytes) {
        Media::Audio
    } else if std::str::from_utf8(bytes).is_ok() && extension(name) == "chr" {
        Media::Text
    } else {
        media(name)
    }
}
impl Browser {
    pub fn new(root: &Path) -> Self {
        let root = if root.is_file() { root.parent().unwrap_or(root) } else { root };
        Self { root: root.into(), packs: Mutex::new(BTreeMap::new()), gallery: Mutex::new(None) }
    }
    fn pack(&self, path: &Path, task: &Task) -> Result<Arc<Archive>> {
        let mut packs = self.packs.lock().map_err(|_| anyhow::anyhow!("RenPy archive lock poisoned"))?;
        if let Some(p) = packs.get(path) {
            return Ok(p.clone());
        }
        let p = Arc::new(Archive::open(path, task)?);
        packs.insert(path.into(), p.clone());
        Ok(p)
    }
    fn members(&self, pack: Arc<Archive>, prefix: &str, task: &Task) -> Result<Vec<Item>> {
        let mut dirs = BTreeMap::<String, usize>::new();
        let mut items = Vec::new();
        for (i, e) in pack.entries.iter().enumerate() {
            task.check()?;
            let Some(tail) = e.name.strip_prefix(prefix) else {
                continue;
            };
            if let Some((dir, _)) = tail.split_once('/') {
                *dirs.entry(dir.into()).or_default() += 1;
            } else {
                items.push(Item {
                    name: tail.into(),
                    kind: ItemKind::File,
                    size: e.size,
                    count: None,
                    time: 0,
                    tag: Tag::media(if extension(&e.name) == "chr" { media_from_bytes(&e.name, &pack.read_prefix(i, 64, task)?) } else { media(&e.name) }),
                    loc: Loc::Engine(Arc::new(Node { pack: pack.clone(), entry: Some(i), prefix: String::new(), root: self.root.clone() })),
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
                tag: Tag::default(),
                loc: Loc::Engine(Arc::new(Node { pack: pack.clone(), entry: None, prefix: format!("{prefix}{name}/"), root: self.root.clone() })),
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
        &crate::Renpy
    }
    fn is_archive(&self, path: &Path) -> bool {
        probe(path)
    }
    fn tools(&self, _: &EngineSettings) -> Vec<Tool> {
        Vec::new()
    }
    fn rebuild(&self, _: &Edit, _: &str, _: &EngineSettings, _: &Task) -> Result<String> {
        anyhow::bail!("RenPy 编译脚本暂不支持回编 / compiled scripts cannot be rebuilt")
    }
    fn children(&self, loc: &Loc, settings: &EngineSettings) -> Result<Vec<Item>> {
        self.children_task(loc, settings, &Task::silent())
    }
    fn children_task(&self, loc: &Loc, _: &EngineSettings, task: &Task) -> Result<Vec<Item>> {
        task.check()?;
        if let Some(node) = loc.engine::<Node>() {
            return self.members(node.pack.clone(), &node.prefix, task);
        }
        let Loc::Path(path) = loc else {
            return Ok(Vec::new());
        };
        if path.is_file() {
            return if probe(path) { self.members(self.pack(path, task)?, "", task) } else { Ok(Vec::new()) };
        }
        let mut items = Vec::new();
        for ent in std::fs::read_dir(path)? {
            task.check()?;
            let ent = ent?;
            let meta = ent.metadata()?;
            let p = ent.path();
            let name = ent.file_name().to_string_lossy().into_owned();
            let kind = if meta.is_dir() {
                ItemKind::Dir
            } else if extension(&name) == "rpa" && probe(&p) {
                ItemKind::Archive
            } else {
                ItemKind::File
            };
            items.push(Item {
                tag: Tag::media(if meta.is_dir() {
                    Media::Binary
                } else if extension(&name) == "chr" {
                    let mut bytes = Vec::new();
                    std::fs::File::open(&p)?.take(64).read_to_end(&mut bytes)?;
                    media_from_bytes(&name, &bytes)
                } else {
                    media(&name)
                }),
                name,
                kind,
                size: meta.len(),
                count: None,
                time: 0,
                loc: Loc::Path(p),
            });
        }
        items.sort_by(|a, b| (a.kind == ItemKind::File, &a.name).cmp(&(b.kind == ItemKind::File, &b.name)));
        Ok(items)
    }
    fn load(&self, loc: &Loc, _: &EngineSettings, task: &Task) -> Result<Content> {
        task.check()?;
        let mut c = Content {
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
        let asset = if let Some(node) = loc.engine::<Node>() {
            let Some(i) = node.entry else {
                return Ok(c);
            };
            let e = &node.pack.entries[i];
            c.notes.push(prop(tr!("封包", "Archive"), node.pack.path.display()));
            Asset { name: e.name.clone(), source: Source::Member(node.pack.clone(), i) }
        } else if let Loc::Path(path) = loc {
            if path.is_dir() || probe(path) {
                return Ok(c);
            }
            Asset { name: path.file_name().unwrap_or_default().to_string_lossy().into_owned(), source: Source::File(path.clone()) }
        } else {
            return Ok(c);
        };
        let ext = extension(&asset.name);
        if crate::catalog::video(&asset.name) {
            c.info = "Ren’Py video".into();
            c.body = Body::Video(asset.movie()?);
            return Ok(c);
        }
        if ext == "avif" {
            c.bytes = Arc::new(asset.read(task)?);
            c.body = Body::Image(vec![crate::avif::frame(&c.bytes)?]);
            task.check()?;
            c.info = "AVIF".into();
            return Ok(c);
        }
        c.bytes = Arc::new(asset.read(task)?);
        let media = media_from_bytes(&asset.name, &c.bytes);
        c.body = match media {
            Media::Image => Body::Image(vec![crate::catalog::frame(&c.bytes)?]),
            Media::Audio => {
                let (a, fmt) = vnab_core::media::decode_audio(&c.bytes)?;
                c.info = fmt;
                Body::Audio(Arc::new(a))
            }
            Media::Text | Media::Script => {
                let lines = if matches!(ext.as_str(), "rpyc" | "rpymc") {
                    let source = match &asset.source {
                        Source::File(p) => {
                            let mut p = p.clone();
                            p.set_extension(if ext == "rpyc" { "rpy" } else { "rpym" });
                            Some(p)
                        }
                        _ => None,
                    };
                    if let Some(p) = source.filter(|p| p.is_file()) {
                        c.notes.push(prop(tr!("源码", "Source"), p.display()));
                        String::from_utf8(std::fs::read(p)?)?.lines().map(str::to_owned).collect()
                    } else {
                        crate::script::decompile(&c.bytes, task)?
                    }
                } else {
                    let decoded = if ext == "chr" { STANDARD.decode(c.bytes.as_slice()).ok().and_then(|b| String::from_utf8(b).ok()) } else { None };
                    if let Some(decoded) = decoded {
                        c.info = "Base64 · UTF-8".into();
                        decoded.lines().map(str::to_owned).collect()
                    } else {
                        std::str::from_utf8(&c.bytes)?.trim_start_matches('\u{feff}').lines().map(str::to_owned).collect()
                    }
                };
                if c.info.is_empty() {
                    c.info = if matches!(ext.as_str(), "rpyc" | "rpymc") { "Ren’Py compiled script" } else { "UTF-8" }.into();
                }
                Body::text(lines, None)
            }
            _ => Body::Info(vec![tr!("此资源暂无专用预览，可查看原始字节。", "No dedicated preview; raw bytes are available.").into()]),
        };
        task.check()?;
        Ok(c)
    }
    fn gallery(&self, _: &EngineSettings, task: &Task) -> Result<Option<Arc<dyn Gallery>>> {
        let mut cache = self.gallery.lock().map_err(|_| anyhow::anyhow!("RenPy gallery lock poisoned"))?;
        if let Some(g) = cache.as_ref() {
            return Ok(Some(g.clone()));
        }
        let g = Arc::new(crate::gallery::Library::build(&self.root, task)?);
        *cache = Some(g.clone());
        Ok(Some(g))
    }
}
