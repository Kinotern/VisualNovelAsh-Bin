//! PFS folders and on-demand previews. Game code is never executed.
use crate::archive::{Archive, probe};
use anyhow::{Context, Result, ensure};
use std::{
    collections::BTreeMap,
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};
use vnab_core::{
    Task,
    browse::{Body, Content, Edit, EngineLoc, EngineSettings, ExportAction, Item, ItemKind, Loc, Media, MovieSource, Tag, Tool},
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
        format!("artemis:{}:{}", self.pack.path.display(), self.entry.map_or_else(|| self.prefix.clone(), |i| self.pack.entries[i].name.clone()))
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
        self.pack.read(self.entry.context("PFS folder has no bytes")?, &Task::silent())
    }
    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}
pub fn extension(name: &str) -> String {
    Path::new(name).extension().unwrap_or_default().to_string_lossy().to_ascii_lowercase()
}
fn media(name: &str) -> Media {
    match extension(name).as_str() {
        "png" | "jpg" | "jpeg" | "bmp" | "webp" => Media::Image,
        "ogg" | "wav" | "mp3" | "flac" => Media::Audio,
        "ogv" | "mp4" | "wmv" | "webm" => Media::Video,
        "ast" | "asb" | "lua" | "ipt" | "iet" | "glsl" | "hlsl" | "ps1" | "bat" => Media::Script,
        "tbl" | "csv" | "sli" | "ini" | "txt" | "json" | "h" => Media::Text,
        _ => Media::Binary,
    }
}
/// Preserve malformed UTF-8 and non-printing controls as the core's reversible byte markers.
pub(crate) fn readable_text(bytes: &[u8]) -> (String, bool) {
    let decoded = vnab_core::encoding::decode(bytes, vnab_core::encoding::Codepage::Utf8);
    let mut marked = std::str::from_utf8(bytes).is_err();
    let mut text = String::with_capacity(decoded.len());
    for c in decoded.chars() {
        if c.is_control() && !matches!(c, '\r' | '\n' | '\t' | '\u{feff}') {
            marked = true;
            let mut buf = [0u8; 4];
            text.push_str("{\\x");
            for b in c.encode_utf8(&mut buf).as_bytes() {
                text.push_str(&format!("{b:02X}"));
            }
            text.push('}');
        } else {
            text.push(c);
        }
    }
    (text, marked)
}
fn asf_header(b: &[u8]) -> bool {
    b.starts_with(&[0x30, 0x26, 0xb2, 0x75, 0x8e, 0x66, 0xcf, 0x11, 0xa6, 0xd9, 0x00, 0xaa, 0x00, 0x62, 0xce, 0x6c])
}
fn stream_asf(input: &mut dyn Read) -> bool {
    let mut head = [0; 16];
    input.read_exact(&mut head).is_ok() && asf_header(&head)
}
fn file_media(path: &Path, name: &str) -> Media {
    let kind = media(name);
    if kind == Media::Binary && std::fs::File::open(path).is_ok_and(|mut f| stream_asf(&mut f)) { Media::Video } else { kind }
}
fn resource_body(catalog: &crate::catalog::Catalog, name: &str, task: &Task) -> Result<(Body, Option<String>)> {
    if let Some(player) = crate::ipt_animation::Player::open(Arc::new(catalog.clone()), name, task)? {
        return player.browser(task);
    }
    Ok((Body::Image(crate::gallery::Library::preview_catalog(catalog, name, "0", 1600, task)?), None))
}
impl Browser {
    pub fn new(root: &Path) -> Self {
        Self {
            root: if root.is_file() { root.parent().unwrap_or(root).into() } else { root.into() },
            packs: Mutex::new(BTreeMap::new()),
            gallery: Mutex::new(None),
        }
    }
    fn library(&self, task: &Task) -> Result<Arc<crate::gallery::Library>> {
        if let Some(g) = self.gallery.lock().map_err(|_| anyhow::anyhow!("gallery cache lock poisoned"))?.clone() {
            return Ok(g);
        }
        let g = Arc::new(crate::gallery::Library::open(&self.root, task)?);
        *self.gallery.lock().map_err(|_| anyhow::anyhow!("gallery cache lock poisoned"))? = Some(g.clone());
        Ok(g)
    }
    fn pack(&self, path: &Path, task: &Task) -> Result<Arc<Archive>> {
        if let Some(p) = self.packs.lock().map_err(|_| anyhow::anyhow!("PFS cache lock poisoned"))?.get(path).cloned() {
            return Ok(p);
        }
        let p = Arc::new(Archive::open(path, task)?);
        self.packs.lock().map_err(|_| anyhow::anyhow!("PFS cache lock poisoned"))?.insert(path.into(), p.clone());
        Ok(p)
    }
    fn members(&self, pack: Arc<Archive>, prefix: &str, task: &Task) -> Result<Vec<Item>> {
        let mut dirs = BTreeMap::<String, usize>::new();
        let mut items = Vec::new();
        for (i, e) in pack.entries.iter().enumerate() {
            task.check()?;
            let Some(tail) = e.name.strip_prefix(prefix) else { continue };
            if let Some((dir, _)) = tail.split_once('/') {
                *dirs.entry(dir.into()).or_default() += 1;
            } else {
                items.push(Item {
                    name: tail.into(),
                    kind: ItemKind::File,
                    size: e.size,
                    count: None,
                    time: 0,
                    tag: Tag::media(media(&e.name)),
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
    fn gallery(&self, _: &EngineSettings, task: &Task) -> Result<Option<Arc<dyn Gallery>>> {
        Ok(Some(self.library(task)?))
    }
    fn root(&self) -> &Path {
        &self.root
    }
    fn engine(&self) -> &'static dyn Engine {
        &crate::Artemis
    }
    fn is_archive(&self, path: &Path) -> bool {
        probe(path)
    }
    fn tools(&self, _: &EngineSettings) -> Vec<Tool> {
        Vec::new()
    }
    fn rebuild(&self, _: &Edit, _: &str, _: &EngineSettings, _: &Task) -> Result<String> {
        anyhow::bail!("暂不支持回编 / rebuilding is not supported")
    }
    fn children(&self, loc: &Loc, settings: &EngineSettings) -> Result<Vec<Item>> {
        self.children_task(loc, settings, &Task::silent())
    }
    fn children_task(&self, loc: &Loc, _: &EngineSettings, task: &Task) -> Result<Vec<Item>> {
        if let Some(n) = loc.engine::<Node>() {
            return self.members(n.pack.clone(), &n.prefix, task);
        }
        let Loc::Path(path) = loc else {
            return Ok(Vec::new());
        };
        if path.is_file() {
            return self.members(self.pack(path, task)?, "", task);
        }
        let mut items = Vec::new();
        for e in std::fs::read_dir(path)? {
            task.check()?;
            let e = e?;
            let p = e.path();
            let m = e.metadata()?;
            let name = e.file_name().to_string_lossy().into_owned();
            let kind = if m.is_dir() {
                ItemKind::Dir
            } else if probe(&p) {
                ItemKind::Archive
            } else {
                ItemKind::File
            };
            items.push(Item {
                name: name.clone(),
                kind,
                size: m.len(),
                count: None,
                time: 0,
                tag: Tag::media(if kind != ItemKind::File { media(&name) } else { file_media(&p, &name) }),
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
        if let Some(n) = loc.engine::<Node>() {
            let Some(i) = n.entry else { return Ok(c) };
            let pack = n.pack.clone();
            if media(&c.name) == Media::Video || extension(&c.name) == "dat" && stream_asf(&mut pack.stream(i)?) {
                c.body = Body::Video(MovieSource::Open(Arc::new(move || Ok(Box::new(pack.stream(i)?)))));
                return Ok(c);
            }
            c.bytes = Arc::new(pack.read(i, task)?);
            let name = &n.pack.entries[i].name;
            if extension(name) == "psb" || extension(name) == "ipt" && crate::ipt::is_image(&c.bytes) {
                let library = self.library(task)?;
                // Explicit pack browsing preserves its own top-level member;
                // dependencies still resolve against the game's effective catalog.
                let local = library.catalog.with_member(n.pack.clone(), i);
                let (body, note) = resource_body(&local, name, task)?;
                c.body = body;
                if let Some(note) = note {
                    c.notes.push(note);
                }
                c.info = "Artemis".into();
                return Ok(c);
            }
        } else if let Loc::Path(path) = loc {
            if path.is_dir() || probe(path) {
                return Ok(c);
            }
            if file_media(path, &c.name) == Media::Video {
                c.body = Body::Video(MovieSource::File(path.clone()));
                return Ok(c);
            }
            ensure!(std::fs::metadata(path)?.len() <= 512 << 20, "file exceeds preview limit");
            c.bytes = Arc::new(std::fs::read(path)?);
            if extension(&c.name) == "psb" || extension(&c.name) == "ipt" && crate::ipt::is_image(&c.bytes) {
                let relative =
                    path.strip_prefix(&self.root).context("resource is outside game root")?.to_str().context("non-Unicode resource path")?.replace('\\', "/");
                let library = self.library(task)?;
                let local = library.catalog.with_loose(&relative, path.clone());
                let (body, note) = resource_body(&local, &relative, task)?;
                c.body = body;
                if let Some(note) = note {
                    c.notes.push(note);
                }
                c.info = "Artemis".into();
                return Ok(c);
            }
        } else {
            return Ok(c);
        };
        c.body = match media(&c.name) {
            Media::Script if extension(&c.name) == "asb" => {
                c.info = "ASB".into();
                Body::text(crate::asb::lines(&c.bytes)?, None)
            }
            Media::Image => Body::Image(vec![frame(&c.bytes)?]),
            Media::Audio => {
                let (a, fmt) = vnab_core::media::decode_audio(&c.bytes)?;
                c.info = fmt;
                Body::Audio(Arc::new(a))
            }
            Media::Text | Media::Script => {
                let (s, marked) = readable_text(&c.bytes);
                if marked {
                    c.notes.push(
                        tr!("部分字节无法直接显示，已保留为十六进制标记。", "Some bytes cannot be displayed directly and are preserved as hex markers.").into(),
                    );
                }
                c.info = "UTF-8".into();
                Body::text(s.trim_start_matches('\u{feff}').lines().map(str::to_owned).collect(), None)
            }
            _ => Body::Info(vec![tr!("此格式暂无专用预览，可查看原始字节。", "No dedicated preview; raw bytes are available.").into()]),
        };
        task.check()?;
        Ok(c)
    }
    fn export_actions(&self, item: &Item, _: &EngineSettings) -> Vec<ExportAction> {
        if item.loc.engine::<Node>().is_some_and(|n| n.entry.is_some()) { vec![ExportAction::raw(item.loc.file_name())] } else { Vec::new() }
    }
    fn export_item(&self, loc: &Loc, id: &str, dest: &Path, _: &EngineSettings, task: &Task) -> Result<String> {
        ensure!(id == vnab_core::browse::action_id::EXPORT_RAW, "unsupported export");
        let n = loc.engine::<Node>().context("not a PFS member")?;
        let mut input = n.pack.stream(n.entry.context("folder has no bytes")?)?;
        ensure!(!vnab_core::pe_audit::is_same_file_path(dest, &n.pack.path), "cannot overwrite source archive");
        let total = vnab_core::fsx::write_atomic_with(dest, |output| {
            let mut buf = [0; 65536];
            let mut total = 0u64;
            loop {
                task.check()?;
                let count = input.read(&mut buf)?;
                if count == 0 {
                    break;
                }
                output.write_all(&buf[..count])?;
                total += count as u64;
            }
            Ok(total)
        })?;
        Ok(format!("{} bytes", total))
    }
}
pub fn frame(bytes: &[u8]) -> Result<vnab_core::browse::Frame> {
    let mut reader = image::ImageReader::new(std::io::Cursor::new(bytes)).with_guessed_format()?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(32768);
    limits.max_image_height = Some(32768);
    limits.max_alloc = Some(256 << 20);
    reader.limits(limits);
    let rgba = reader.decode()?.into_rgba8();
    Ok(vnab_core::browse::Frame { width: rgba.width(), height: rgba.height(), channels: 4, pixels: rgba.into_raw(), delay_ms: 0 })
}

#[cfg(test)]
mod preview_tests {
    use super::*;
    #[test]
    fn malformed_text_and_controls_remain_readable_and_reversible() -> Result<()> {
        let source = b"normal\n\x00\xff{\\x12}\xc2\x85";
        let (text, marked) = readable_text(source);
        assert!(marked && !text.chars().any(|c| c.is_control() && c != '\n'));
        assert_eq!(vnab_core::encoding::encode(&text, vnab_core::encoding::Codepage::Utf8)?, source);
        assert_eq!(readable_text(b"plain\ntext"), ("plain\ntext".into(), false));
        Ok(())
    }
    #[test]
    fn asf_dat_is_streamed_and_unrelated_dat_stays_binary() -> Result<()> {
        let root = std::env::temp_dir().join(format!(
            "vnab-asf-{}-{}",
            std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)?.as_nanos()
        ));
        std::fs::create_dir(&root)?;
        let result = (|| -> Result<()> {
            let header = [0x30, 0x26, 0xb2, 0x75, 0x8e, 0x66, 0xcf, 0x11, 0xa6, 0xd9, 0, 0xaa, 0, 0x62, 0xce, 0x6c];
            let path = root.join("clip.dat");
            std::fs::write(&path, header)?;
            std::fs::write(root.join("other.dat"), b"unrelated binary")?;
            let b = Browser::new(&root);
            let settings = EngineSettings::default();
            let list = b.children(&Loc::Path(root.clone()), &settings)?;
            let clip = list.iter().find(|i| i.name == "clip.dat").unwrap();
            let c = b.load(&clip.loc, &settings, &Task::silent())?;
            assert!(matches!(c.body,Body::Video(MovieSource::File(ref p)) if p==&path));
            assert!(c.bytes.is_empty());
            let c = b.load(&Loc::Path(root.join("other.dat")), &settings, &Task::silent())?;
            assert!(!matches!(c.body, Body::Video(_)));
            Ok(())
        })();
        if root.parent() == Some(std::env::temp_dir().as_path()) {
            std::fs::remove_dir_all(&root)?;
        }
        result
    }
}
