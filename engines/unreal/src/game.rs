use crate::{
    archive::{Archive, Entry},
    assets::{Asset, Catalog},
    extra::{self, Auxiliary},
    gallery::Library,
    playback,
    zen::{self, Package},
};
use anyhow::{Context, Result, bail, ensure};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};
use vnab_core::{
    Task,
    browse::{Body, Content, Edit, EngineLoc, EngineSettings, Item, ItemKind, Loc, Media, MovieSource, Tag, Tool},
    engine::{Engine, Gallery, Game},
};

pub struct Store {
    pub root: PathBuf,
    pub archives: Vec<Archive>,
    pub files: BTreeMap<String, (usize, Entry)>,
    prefix: String,
    pub classes: zen::Classes,
    stamp: String,
}
impl Store {
    pub fn open(root: &Path, task: &Task) -> Result<Self> {
        let dir = crate::locate(root).context("Unreal IoStore v8 not found")?;
        let project = dir.parent().and_then(Path::parent).and_then(Path::file_name).context("project root")?;
        let prefix = format!("{}/Content/", project.to_string_lossy());
        let mut paths = std::fs::read_dir(&dir)?.map(|e| e.map(|e| e.path())).collect::<std::io::Result<Vec<_>>>()?;
        paths.sort();
        let mut files = BTreeMap::new();
        let mut archives = vec![];
        let mut stamp = String::new();
        let mut classes = None;
        for path in paths {
            task.check()?;
            let extension = path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
            let ext = extension.as_str();
            if !matches!(ext, "utoc" | "ucas" | "pak") {
                continue;
            }
            let m = path.metadata()?;
            stamp.push_str(&format!("{}:{:?};", m.len(), m.modified()?));
            if ext == "ucas" {
                continue;
            }
            let a = if ext == "pak" { Archive::pak(&path) } else { Archive::toc(&path) }.with_context(|| path.display().to_string())?;
            if let Some(&e) = a.entries.get("ScriptObjects") {
                classes = Some(zen::global(&a.get(e, usize::MAX)?)?);
            }
            for (path, &e) in &a.entries {
                if let Some(k) = path.strip_prefix(&prefix) {
                    ensure!(files.insert(k.to_owned(), (archives.len(), e)).is_none(), "ambiguous Unreal package: {k}");
                }
            }
            archives.push(a);
        }
        Ok(Self { root: root.into(), archives, files, prefix, stamp, classes: classes.context("global.utoc")? })
    }
    pub fn get(&self, path: &str, cap: usize) -> Result<Vec<u8>> {
        let &(a, e) = self.files.get(path).with_context(|| format!("missing {path}"))?;
        self.archives[a].get(e, cap).with_context(|| path.to_owned())
    }
    pub fn movie(&self, path: &str) -> Result<MovieSource> {
        let &(a, e) = self.files.get(path).with_context(|| format!("missing movie {path}"))?;
        self.archives[a].movie(e)
    }
    fn find(&self, path: &Path) -> Option<usize> {
        self.archives.iter().position(|a| {
            a.path.as_os_str().eq_ignore_ascii_case(path.as_os_str())
                || a.path.extension().is_some_and(|e| e.eq_ignore_ascii_case("utoc"))
                    && a.path.with_extension("ucas").as_os_str().eq_ignore_ascii_case(path.as_os_str())
        })
    }
}
pub struct Browser {
    pub store: Arc<Store>,
    cache: Mutex<Option<Arc<Catalog>>>,
}
impl Browser {
    pub fn new(root: &Path, task: &Task) -> Result<Self> {
        Ok(Self { store: Arc::new(Store::open(root, task)?), cache: Mutex::new(None) })
    }
    pub fn catalog(&self, task: &Task) -> Result<Arc<Catalog>> {
        let mut guard = self.cache.lock().map_err(|_| anyhow::anyhow!("catalog lock"))?;
        if let Some(c) = guard.as_ref() {
            return Ok(c.clone());
        }
        let cat = Arc::new(Catalog::scan(&self.store, task)?);
        *guard = Some(cat.clone());
        Ok(cat)
    }
    fn list(&self, archive: Option<usize>, prefix: &str, task: &Task) -> Result<Vec<Item>> {
        let mut rows = BTreeMap::new();
        let mut add = |path: &str, size: usize| -> Result<()> {
            task.check()?;
            let Some(tail) = path.strip_prefix(prefix) else { return Ok(()) };
            let (name, folder) = tail.split_once('/').map_or((tail, false), |(f, _)| (f, true));
            if rows.contains_key(name) {
                return Ok(());
            }
            let key = format!("{prefix}{name}");
            let mut member = Node { store: self.store.clone(), archive, key, folder, aux: None };
            if !folder
                && member.project().is_none()
                && let Some(i) = archive
                && let Some(stem) = member.key.strip_suffix(".uasset").or_else(|| member.key.strip_suffix(".ubulk"))
            {
                member.aux = Auxiliary::probe(&self.store.archives[i], stem, &self.store.classes).ok().flatten();
            }
            let ext = name.rsplit('.').next().unwrap_or("").to_ascii_lowercase();
            let ty = if folder {
                Media::Unknown
            } else if let Some(aux) = &member.aux {
                aux.tag()
            } else if ext == "mp4" {
                Media::Video
            } else if matches!(ext.as_str(), "png" | "svg") {
                Media::Image
            } else if let Some(id) = member.project().filter(|s| s.ends_with(".uasset")) {
                self.catalog(task)?.assets.get(id).map_or(Media::Data, Asset::tag)
            } else if let Some(id) = member.project().filter(|s| s.ends_with(".ubulk")) {
                let cat = self.catalog(task)?;
                if cat.bulk_texture(id).is_some() {
                    Media::Image
                } else if cat.sound_owner(id).is_some() {
                    Media::Audio
                } else {
                    Media::Data
                }
            } else if matches!(ext.as_str(), "locres" | "locmeta" | "umap" | "uasset" | "scriptobjects") {
                Media::Data
            } else if matches!(ext.as_str(), "ini" | "tps" | "uplugin" | "upluginmanifest" | "uproject") {
                Media::Text
            } else {
                Media::Binary
            };
            rows.insert(
                name.to_owned(),
                Item {
                    name: name.to_owned(),
                    kind: if folder { ItemKind::Group } else { ItemKind::File },
                    size: if folder { 0 } else { size as u64 },
                    count: None,
                    time: 0,
                    tag: Tag::media(ty),
                    loc: Loc::Engine(Arc::new(member)),
                },
            );
            Ok(())
        };
        if let Some(a) = archive {
            for (path, e) in self.store.archives[a].entries.range(prefix.to_owned()..).take_while(|(k, _)| k.starts_with(prefix)) {
                add(path, e.size)?
            }
        } else {
            for (path, (_, e)) in self.store.files.range(prefix.to_owned()..).take_while(|(k, _)| k.starts_with(prefix)) {
                add(path, e.size)?
            }
        }
        Ok(rows.into_values().collect())
    }
}
struct Node {
    store: Arc<Store>,
    archive: Option<usize>,
    key: String,
    folder: bool,
    aux: Option<Auxiliary>,
}
impl Node {
    fn project(&self) -> Option<&str> {
        if self.archive.is_some() { self.key.strip_prefix(&self.store.prefix) } else { Some(&self.key) }
    }
    fn source(&self) -> Result<(&Archive, Entry)> {
        if let Some(i) = self.archive {
            let a = &self.store.archives[i];
            return Ok((a, *a.entries.get(&self.key).context("member")?));
        }
        let &(i, e) = self.store.files.get(&self.key).context("project file")?;
        Ok((&self.store.archives[i], e))
    }
}
impl EngineLoc for Node {
    fn key(&self) -> String {
        format!("unreal:{}:{:?}:{}", self.store.root.display(), self.archive, self.key)
    }
    fn cache_key(&self) -> String {
        format!("{}@{}", self.key(), self.store.stamp)
    }
    fn file_name(&self) -> String {
        if self.key.is_empty() { "Game".into() } else { self.key.rsplit('/').next().unwrap_or_default().into() }
    }
    fn name(&self) -> String {
        let root = self.archive.map_or_else(|| self.store.root.join("Game"), |i| self.store.archives[i].path.clone());
        root.join(&self.key).display().to_string()
    }
    fn is_container(&self) -> bool {
        self.folder
    }
    fn game_root(&self) -> Option<PathBuf> {
        Some(self.store.root.clone())
    }
    fn read(&self) -> Result<Vec<u8>> {
        let (a, e) = self.source()?;
        a.get(e, usize::MAX)
    }
    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}
impl Game for Browser {
    fn engine(&self) -> &'static dyn Engine {
        &crate::Unreal
    }
    fn root(&self) -> &Path {
        &self.store.root
    }
    fn is_archive(&self, path: &Path) -> bool {
        self.store.find(path).is_some()
    }
    fn tools(&self, _: &EngineSettings) -> Vec<Tool> {
        vec![]
    }
    fn rebuild(&self, _: &Edit, _: &str, _: &EngineSettings, _: &Task) -> Result<String> {
        bail!("{}", tr!("仅支持读取", "Read only"))
    }
    fn children(&self, loc: &Loc, s: &EngineSettings) -> Result<Vec<Item>> {
        self.children_task(loc, s, &Task::silent())
    }
    fn children_task(&self, loc: &Loc, _: &EngineSettings, task: &Task) -> Result<Vec<Item>> {
        task.check()?;
        if let Some(n) = loc.engine::<Node>() {
            if !n.folder {
                return Ok(vec![]);
            }
            return self.list(n.archive, &if n.key.is_empty() { String::new() } else { format!("{}/", n.key) }, task);
        }
        let Loc::Path(p) = loc else { return Ok(vec![]) };
        if let Some(i) = self.store.find(p) {
            return self.list(Some(i), "", task);
        }
        if !p.as_os_str().eq_ignore_ascii_case(self.store.root.as_os_str()) {
            return Ok(vec![]);
        }
        let mut items = vec![Item {
            name: "Game".into(),
            size: 0,
            count: Some(self.store.files.len()),
            kind: ItemKind::Group,
            time: 0,
            tag: Tag::media(Media::Unknown),
            loc: Loc::Engine(Arc::new(Node { store: self.store.clone(), archive: None, key: String::new(), folder: true, aux: None })),
        }];
        for a in &self.store.archives {
            items.push(Item {
                name: a.path.file_name().unwrap_or_default().to_string_lossy().into_owned(),
                kind: ItemKind::Archive,
                count: Some(a.entries.len()),
                size: a.path.metadata()?.len(),
                time: 0,
                tag: Tag::media(Media::Unknown),
                loc: Loc::Path(a.path.clone()),
            })
        }
        Ok(items)
    }
    fn gallery(&self, settings: &EngineSettings, task: &Task) -> Result<Option<Arc<dyn Gallery>>> {
        Ok(Some(Arc::new(Library::new(self.store.clone(), self.catalog(task)?, crate::sequence::remaining_lp(settings))?)))
    }
    fn load(&self, loc: &Loc, settings: &EngineSettings, task: &Task) -> Result<Content> {
        task.check()?;
        let mut c = Content {
            key: loc.key(),
            name: loc.file_name(),
            bytes: Arc::default(),
            notes: vec![],
            info: "Unreal Engine 5".into(),
            body: Body::Info(vec![]),
            edit: None,
            merged: None,
            diff: None,
            inspect: None,
        };
        let Some(n) = loc.engine::<Node>().filter(|n| !n.folder) else { return Ok(c) };
        let (a, e) = n.source()?;
        c.notes.push(a.path.display().to_string());
        c.info = format!("{} B", e.size);
        let ext = n.key.rsplit('.').next().unwrap_or("").to_ascii_lowercase();
        if ext == "mp4" {
            c.body = Body::Video(a.movie(e)?);
            return Ok(c);
        }
        if let Some(key) = n.project().filter(|s| s.ends_with(".ubulk") || s.ends_with(".uasset")) {
            let cat = self.catalog(task)?;
            if let Some(owner) = cat.sound_owner(key) {
                let bulk_path = format!("{}.ubulk", owner.strip_suffix(".uasset").context("audio owner")?);
                let data = self.store.get(owner, usize::MAX)?;
                let pkg = Package::parse(&data, &self.store.classes)?;
                let raw = self.store.get(&bulk_path, usize::MAX)?;
                match crate::binka::preview(&pkg, &data, &raw, task) {
                    Ok(audio) => {
                        c.info = format!("BINKA · {} Hz · {} ch · {:.2} s", audio.rate, audio.channels.len(), audio.seconds());
                        c.body = Body::Audio(Arc::new(audio));
                    }
                    Err(e) => {
                        task.check()?;
                        c.info = format!("SoundWave · {e:#}");
                        c.body = cat.details(&pkg, &data)?;
                    }
                }
                c.bytes = Arc::new(if key == owner { data } else { raw });
                return Ok(c);
            }
        }
        if let Some(key) = n.project().filter(|s| s.ends_with(".ubulk")) {
            let cat = self.catalog(task)?;
            if let Some(k) = cat.bulk_texture(key) {
                let play = playback::render(&self.store, &cat, k, false, task)?;
                c.info = format!("{} · {k}", play.description());
                c.body = play.body();
                c.bytes = Arc::new(n.read()?);
                return Ok(c);
            }
        }
        if let Some(k) = n.project().filter(|s| s.ends_with(".uasset")) {
            let cat = self.catalog(task)?;
            if let Some(asset) = cat.assets.get(k) {
                if let Some(path) = cat.movie_path(k)? {
                    c.info = format!("FileMediaSource · {path}");
                    c.bytes = Arc::new(n.read()?);
                    c.body = Body::Video(self.store.movie(path)?);
                    return Ok(c);
                }
                if asset.tag() == Media::Image {
                    let play = playback::render(&self.store, &cat, k, false, task)?;
                    c.info = play.description();
                    c.body = play.body();
                    c.bytes = Arc::new(n.read()?);
                    return Ok(c);
                }
                c.info = match asset {
                    Asset::Text => "LocalizeTextData".into(),
                    Asset::Script => "ChobiScript".into(),
                    Asset::Object(s) => s.clone(),
                    _ => c.info,
                };
            }
        }
        c.bytes = Arc::new(n.read()?);
        let raw = c.bytes.clone();
        let x = &raw;
        if let Some(aux) = &n.aux {
            (c.info, c.body) = aux.preview(a, &n.key, x, &self.store.classes, task)?;
        } else if let Some(stem) = n.key.strip_suffix(".ubulk") {
            let owner = format!("{stem}.uasset");
            // Game/ keys are relative to the project's Content directory;
            // archive keys include the mount prefix. Never mix the two.
            let source = if n.archive.is_none() {
                self.store.files.get(&owner).map(|&(i, entry)| (&self.store.archives[i], entry))
            } else {
                a.entries.get(&owner).map(|&entry| (a, entry))
            };
            if let Some((archive, entry)) = source {
                let data = archive.get(entry, 16 << 20)?;
                if let Ok(pkg) = Package::parse(&data, &self.store.classes) {
                    let class = if pkg.has("StaticMesh") { "StaticMesh" } else { "BulkData" };
                    c.info = format!("{class} · {} B", e.size);
                    let mut lines = vec![format!("{}: {owner}", tr!("所属资源", "Owner"))];
                    if class == "StaticMesh" {
                        lines.push(
                            tr!("渲染网格来自所属资源，原件导出保留当前数据块。", "Geometry comes from the owner. Raw export preserves this chunk.").into(),
                        );
                    }
                    for i in 0..pkg.bulk_count() {
                        let (offset, len, flags) = pkg.bulk_entry(i)?;
                        lines.push(format!("#{i}  0x{offset:X} + {len} B  ·  flags 0x{flags:X}"));
                    }
                    c.body = Body::text(lines, None);
                    if pkg.has("StaticMesh")
                        && let Err(err) = crate::mesh::attach(&mut c, &self.store, &pkg, &data, task)
                    {
                        task.check()?;
                        c.notes.push(format!("StaticMesh · {err:#}"));
                    }
                }
            }
        } else if ext == "svg" {
            match extra::svg(x) {
                Ok(frame) => c.body = Body::Image(vec![frame]),
                Err(err) => {
                    c.notes.push(err.to_string());
                    if let Ok(src) = std::str::from_utf8(x) {
                        c.body = Body::text(src.lines().map(str::to_owned).collect(), None);
                    }
                }
            }
        } else if matches!(ext.as_str(), "locres" | "locmeta") {
            match if ext == "locres" { extra::locres(x, task) } else { extra::locmeta(x) } {
                Ok(body) => c.body = body,
                Err(err) => {
                    task.check()?;
                    c.notes.push(err.to_string());
                }
            }
        } else if n.key == "ScriptObjects" {
            let mut rows: Vec<_> = self.store.classes.iter().collect();
            rows.sort_unstable_by_key(|(id, _)| **id);
            c.body = Body::text(rows.into_iter().map(|(id, name)| format!("0x{id:016X}  {name}")).collect(), None);
        } else if n.key.ends_with(".uasset") || n.key.ends_with(".umap") {
            match Package::parse(x, &self.store.classes) {
                Ok(pkg) => {
                    let cat = self.catalog(task)?;
                    c.body = cat.details(&pkg, x)?;
                    if let Err(err) = crate::sequence::attach(&mut c, &self.store, &cat, &pkg, x, settings, task) {
                        task.check()?;
                        c.notes.push(format!("Sequencer · {err:#}"));
                    }
                    if ext == "umap"
                        && let Err(err) = crate::level::attach_mode(&mut c, &self.store, &pkg, x, crate::scene_mode::Mode::from_settings(settings), task)
                    {
                        task.check()?;
                        c.notes.push(format!("Level · {err:#}"));
                    }
                    if pkg.has("StaticMesh")
                        && let Err(err) = crate::mesh::attach(&mut c, &self.store, &pkg, x, task)
                    {
                        task.check()?;
                        c.notes.push(format!("StaticMesh · {err:#}"));
                    }
                }
                Err(err) => c.notes.push(err.to_string()),
            }
        } else if ext == "png" {
            let mut reader = image::ImageReader::with_format(std::io::Cursor::new(x.as_slice()), image::ImageFormat::Png);
            reader.limits(image::Limits::default());
            c.body = Body::Image(vec![playback::frame(reader.decode()?.into_rgba8())]);
        } else if let Ok(text) = std::str::from_utf8(x)
            && !text.contains('\0')
        {
            c.body = Body::text(text.lines().map(str::to_owned).collect(), None)
        }
        Ok(c)
    }
}
