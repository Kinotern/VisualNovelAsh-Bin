//! PAC browsing, member previews, and work-directory script edits.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, Result, bail};
use vnab_core::Task;
use vnab_core::browse::{Body, Content, Edit, EngineLoc, EngineSettings, Frame, Item, ItemKind, Loc, Media, MovieSource, Origin, Tag, Tool, prop};
use vnab_core::engine::{Engine, Game};

use crate::pac::Archive;

#[derive(Clone)]
pub(crate) struct Pack {
    pub(crate) path: PathBuf,
    pub(crate) label: String,
    pub(crate) data: Arc<Archive>,
    pub(crate) names: HashMap<String, usize>,
}

#[derive(Clone)]
pub struct SoftpalGame {
    root: PathBuf,
    pub(crate) packs: Vec<Pack>,
}

#[derive(Debug)]
pub struct PacLoc {
    root: PathBuf,
    path: PathBuf,
    label: String,
    index: Option<usize>,
    member: Option<String>,
}

impl PacLoc {
    fn new(root: &Path, path: &Path, label: &str, index: Option<usize>, member: Option<&str>) -> Self {
        Self { root: root.to_path_buf(), path: path.to_path_buf(), label: label.to_owned(), index, member: member.map(str::to_owned) }
    }
}

impl EngineLoc for PacLoc {
    fn key(&self) -> String {
        format!("softpal:{}:{}", self.path.display(), self.index.map_or_else(String::new, |x| x.to_string()))
    }
    fn cache_key(&self) -> String {
        let stamp = std::fs::metadata(&self.path)
            .ok()
            .and_then(|m| m.modified().ok())
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map_or(0, |d| d.as_nanos());
        format!("{}@{stamp}", self.key())
    }
    fn name(&self) -> String {
        self.member.as_ref().map_or_else(|| self.label.clone(), |name| format!("{}\\{name}", self.label))
    }
    fn file_name(&self) -> String {
        self.member.clone().unwrap_or_else(|| self.label.clone())
    }
    fn is_container(&self) -> bool {
        self.index.is_none()
    }
    fn game_root(&self) -> Option<PathBuf> {
        Some(self.root.clone())
    }
    fn read(&self) -> Result<Vec<u8>> {
        let index = self.index.context(tr!("不是封包成员", "not an archive member"))?;
        Ok(Archive::open(&self.path)?.payload(index)?.to_vec())
    }
    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}

fn media(name: &str) -> Media {
    match Path::new(name).extension().map(|x| x.to_string_lossy().to_ascii_lowercase()).as_deref() {
        Some("pgd" | "bmp" | "tga" | "png") => Media::Image,
        Some("ogg" | "wav") => Media::Audio,
        Some("mpg" | "mpeg" | "mp4") => Media::Video,
        Some("csv" | "txt" | "ini") => Media::Text,
        Some("ani" | "src") => Media::Script,
        Some("mix" | "dat") => Media::Data,
        _ => Media::Binary,
    }
}

fn frame_from_standard(bytes: &[u8], name: &str) -> Result<Frame> {
    let decoded = if name.to_ascii_lowercase().ends_with(".tga") {
        image::load_from_memory_with_format(bytes, image::ImageFormat::Tga)
    } else {
        image::load_from_memory(bytes)
    };
    let img = decoded.context(tr!("无法解码图片", "cannot decode image"))?.to_rgba8();
    Ok(Frame { width: img.width(), height: img.height(), channels: 4, pixels: img.into_raw(), delay_ms: 0 })
}

fn src_info(pack: &Pack, bytes: &[u8]) -> Vec<String> {
    if !bytes.starts_with(b"Sv20") {
        return vec![tr!("未知 SRC 二进制格式；可导出原始文件", "Unknown SRC binary format; raw export is available").into()];
    }
    let points = pack.names.get("point.dat").and_then(|&i| pack.data.payload(i).ok()).map(crate::dat::decoded).filter(|v| v.starts_with(b"$POINT_LIST_****"));
    let count = points.as_ref().map_or(0, |v| (v.len() - 16) / 4);
    vec![
        tr!("Sv20 编译脚本；不是 UTF-8 / Shift-JIS 文本", "Sv20 compiled script; not UTF-8 or Shift-JIS text").into(),
        trf!("文件大小：{} 字节", "File size: {} bytes", bytes.len()),
        trf!("POINT.DAT 中的脚本位置：{count} 个", "Script positions in POINT.DAT: {count}"),
        tr!(
            "目前只提供原件导出；指令及分支尚未完整逆向，不能安全按文本回编",
            "Raw export is available; instruction and branch semantics need further reverse engineering before safe text rebuilding"
        )
        .into(),
    ]
}

impl SoftpalGame {
    pub fn open(root: &Path) -> Result<Self> {
        Self::open_task(root, &Task::silent())
    }

    pub fn open_task(root: &Path, task: &Task) -> Result<Self> {
        let mut paths: Vec<_> = std::fs::read_dir(root)
            .with_context(|| root.display().to_string())?
            .filter_map(|e| e.ok().map(|x| x.path()))
            .filter(|p| p.is_file() && p.extension().is_some_and(|x| x.eq_ignore_ascii_case("pac")))
            .collect();
        paths.sort();
        let mut packs = Vec::new();
        for path in paths {
            task.check()?;
            let Ok(data) = Archive::open(&path) else { continue };
            let label = path.file_name().map_or_else(String::new, |x| x.to_string_lossy().into_owned());
            let names = data.entries().iter().enumerate().map(|(i, e)| (e.name.to_ascii_lowercase(), i)).collect();
            packs.push(Pack { path, label, data: Arc::new(data), names });
        }
        if packs.is_empty() {
            bail!("{}", trf!("{} 中没有可读的 Amuse Craft PAC", "no readable Amuse Craft PAC in {}", root.display()));
        }
        Ok(Self { root: root.to_path_buf(), packs })
    }

    pub fn archive_count(&self) -> usize {
        self.packs.len()
    }
    pub fn member_count(&self) -> usize {
        self.packs.iter().map(|p| p.data.entries().len()).sum()
    }

    fn pack_by_path(&self, path: &Path) -> Result<&Pack> {
        self.packs.iter().find(|p| p.path == path).with_context(|| trf!("封包未索引：{}", "archive not indexed: {}", path.display()))
    }

    fn pack_by_label(&self, label: &str) -> Result<&Pack> {
        self.packs.iter().find(|p| p.label.eq_ignore_ascii_case(label)).with_context(|| trf!("没有封包 {label}", "archive not found: {label}"))
    }

    fn member_item(&self, pack: &Pack, index: usize) -> Item {
        let e = &pack.data.entries()[index];
        let mut tag = Tag::media(media(&e.name));
        if pack.label.to_ascii_lowercase().starts_with("update") {
            tag.origin = Some(Origin::update(pack.label.clone(), false));
        }
        Item {
            name: e.name.clone(),
            kind: ItemKind::File,
            size: u64::from(e.size),
            count: None,
            time: 0,
            loc: Loc::Engine(Arc::new(PacLoc::new(&self.root, &pack.path, &pack.label, Some(index), Some(&e.name)))),
            tag,
        }
    }

    fn archive_items(&self, path: &Path) -> Result<Vec<Item>> {
        let pack = self.pack_by_path(path)?;
        let mut out: Vec<_> = (0..pack.data.entries().len()).map(|i| self.member_item(pack, i)).collect();
        out.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(out)
    }

    fn list_dir(&self, dir: &Path) -> Result<Vec<Item>> {
        let mut out = Vec::new();
        for entry in std::fs::read_dir(dir).with_context(|| dir.display().to_string())? {
            let entry = entry?;
            let path = entry.path();
            let name = entry.file_name().to_string_lossy().into_owned();
            let kind = if path.is_dir() {
                ItemKind::Dir
            } else if self.packs.iter().any(|p| p.path == path) {
                ItemKind::Archive
            } else {
                ItemKind::File
            };
            let count = if kind == ItemKind::Archive { Some(self.pack_by_path(&path)?.data.entries().len()) } else { None };
            let size = if kind == ItemKind::Dir { 0 } else { entry.metadata().map_or(0, |m| m.len()) };
            let tag = if kind == ItemKind::File { Tag::media(media(&name)) } else { Tag::default() };
            out.push(Item { name, kind, size, count, time: 0, loc: Loc::Path(path), tag });
        }
        out.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(out)
    }

    fn archive_content(&self, pack: &Pack, key: String) -> Content {
        let count = pack.data.entries().len();
        Content {
            key,
            name: pack.label.clone(),
            bytes: Arc::new(Vec::new()),
            info: trf!("Amuse Craft PAC · {count} 项", "Amuse Craft PAC · {count} entries"),
            notes: vec![prop(tr!("封包大小", "Archive size"), vnab_core::log::size(pack.data.file_size() as u64))],
            body: Body::Info(vec![trf!("{count} 个成员；目录从 0x804 开始，每项 40 字节", "{count} members; index at 0x804, 40 bytes per entry")]),
            edit: None,
            merged: None,
            diff: None,
            inspect: None,
        }
    }

    fn baseline(&self, preferred: &Pack, name: &str) -> Result<Vec<u8>> {
        if let Some(&i) = preferred.names.get(&name.to_ascii_lowercase()) {
            return Ok(preferred.data.payload(i)?.to_vec());
        }
        // A delta normally names a file in its own PAC. Search other packs only
        // for variants that store the baseline in a separate update archive.
        let found = self.packs.iter().rev().find_map(|p| p.names.get(&name.to_ascii_lowercase()).map(|&i| (p, i)));
        let (pack, i) = found.with_context(|| trf!("缺少 PGD 底图 {name}", "missing PGD baseline {name}"))?;
        Ok(pack.data.payload(i)?.to_vec())
    }

    pub(crate) fn render_member(&self, pack: &Pack, index: usize) -> Result<Frame> {
        let e = pack.data.entries().get(index).context("member index")?;
        let bytes = pack.data.payload(index)?;
        if e.name.to_ascii_lowercase().ends_with(".pgd") {
            crate::pgd::decode(bytes, |name| self.baseline(pack, name))
        } else {
            frame_from_standard(bytes, &e.name)
        }
    }

    pub fn render(&self, archive: &str, member: &str) -> Result<Frame> {
        let pack = self.pack_by_label(archive)?;
        let index = pack.names.get(&member.to_ascii_lowercase()).context("member not found")?;
        self.render_member(pack, *index)
    }

    fn member_content(&self, pack: &Pack, index: usize, key: String, task: &Task) -> Result<Content> {
        task.check()?;
        let e = pack.data.entries().get(index).context("member index")?;
        let bytes = pack.data.payload(index)?.to_vec();
        let extra = if let Ok(Some(name)) = crate::pgd::base_name(&bytes) { vec![prop(tr!("底图", "Baseline"), name)] } else { Vec::new() };
        let ext = Path::new(&e.name).extension().map(|x| x.to_string_lossy().to_ascii_lowercase());
        let editable = match ext.as_deref() {
            Some("mix") => crate::script::mix_text(&bytes).ok(),
            Some("ani") => crate::script::ani_text(&bytes).ok(),
            Some("dat") => crate::dat::preview(&e.name, &bytes).ok().and_then(|(text, can_edit)| can_edit.then_some(text)),
            _ => None,
        };
        let font_view = (ext.as_deref() == Some("dat") && crate::dat::kind(&e.name) == Some(crate::dat::Kind::Font))
            .then(|| crate::dat::preview(&e.name, &bytes).ok().map(|(text, _)| text))
            .flatten();
        let body = match media(&e.name) {
            Media::Image => Body::Image(vec![self.render_member(pack, index)?]),
            Media::Audio if e.name.to_ascii_lowercase().ends_with(".ogg") => {
                let (audio, _) = vnab_media::audio::decode_ogg(&bytes)?;
                Body::Audio(Arc::new(audio))
            }
            Media::Video => Body::Video(MovieSource::Bytes(Arc::new(bytes.clone()))),
            Media::Text => {
                let text = std::str::from_utf8(&bytes).map(str::to_owned).unwrap_or_else(|_| encoding_rs::SHIFT_JIS.decode(&bytes).0.into_owned());
                Body::text(text.lines().map(str::to_owned).collect(), None)
            }
            Media::Script if ext.as_deref() == Some("src") => Body::Info(src_info(pack, &bytes)),
            _ => editable.as_ref().or(font_view.as_ref()).map_or_else(
                || Body::Info(vec![tr!("可查看十六进制并导出原始成员", "View hex bytes or export the original member").into()]),
                |text| Body::text(text.lines().map(str::to_owned).collect(), None),
            ),
        };
        let mut notes = vec![
            prop(tr!("封包", "Archive"), &pack.label),
            prop(tr!("偏移", "Offset"), format!("0x{:X}", e.offset)),
            prop(tr!("长度", "Length"), vnab_core::log::size(u64::from(e.size))),
        ];
        notes.extend(extra);
        if editable.is_some() {
            if ext.as_deref() == Some("ani") {
                notes.push(
                    tr!(
                        "ANI 已按动画指令解码；可修改命名参数，保存时保持原指令长度",
                        "ANI is decoded into animation commands; edit named values while preserving instruction lengths"
                    )
                    .into(),
                );
            } else if ext.as_deref() == Some("mix") {
                notes.push(tr!("MIX 每行一个语音名；保存时回封到工作目录", "MIX has one voice name per line; saving repacks into the work directory").into());
            } else {
                notes
                    .push(tr!("DAT 已按实际表类型解码；修改后回封到工作目录", "DAT is decoded by its table type; edits repack into the work directory").into());
            }
        }
        let edit = editable.map(|_| {
            let folder = if ext.as_deref() == Some("ani") { vnab_core::workplace::Text::Scr.wk() } else { vnab_core::workplace::Text::Data.wk() };
            Edit {
                saved: folder.under(&self.work()).join(&pack.label).join(format!("{}.txt", e.name)),
                kind: format!("softpal:{}\t{}\t{}", ext.as_deref().unwrap_or_default(), pack.label, e.name),
                game: Some(self.root.clone()),
            }
        });
        Ok(Content {
            key,
            name: e.name.clone(),
            bytes: Arc::new(bytes),
            info: format!("{} · {}", e.name.rsplit('.').next().unwrap_or("PAC"), vnab_core::log::size(u64::from(e.size))),
            notes,
            body,
            edit,
            merged: None,
            diff: None,
            inspect: None,
        })
    }
}

impl Game for SoftpalGame {
    fn engine(&self) -> &'static dyn Engine {
        &crate::engine::SoftpalEngine
    }
    fn root(&self) -> &Path {
        &self.root
    }
    fn children(&self, loc: &Loc, _settings: &EngineSettings) -> Result<Vec<Item>> {
        match loc {
            Loc::Path(p) if p.is_dir() => self.list_dir(p),
            Loc::Path(p) if self.is_archive(p) => self.archive_items(p),
            Loc::Engine(inner) => {
                let loc = inner.as_any().downcast_ref::<PacLoc>().context("unexpected location type")?;
                if loc.index.is_none() { self.archive_items(&loc.path) } else { Ok(Vec::new()) }
            }
            _ => Ok(Vec::new()),
        }
    }
    fn is_archive(&self, path: &Path) -> bool {
        path.extension().is_some_and(|x| x.eq_ignore_ascii_case("pac")) && self.packs.iter().any(|p| p.path == path)
    }
    fn load(&self, loc: &Loc, _settings: &EngineSettings, task: &Task) -> Result<Content> {
        match loc {
            Loc::Path(p) if self.is_archive(p) => Ok(self.archive_content(self.pack_by_path(p)?, loc.key())),
            Loc::Engine(inner) => {
                let inner = inner.as_any().downcast_ref::<PacLoc>().context("unexpected location type")?;
                let pack = self.pack_by_path(&inner.path)?;
                match inner.index {
                    Some(i) => self.member_content(pack, i, loc.key(), task),
                    None => Ok(self.archive_content(pack, loc.key())),
                }
            }
            Loc::Path(p) => {
                let bytes = std::fs::read(p).with_context(|| p.display().to_string())?;
                let name = p.file_name().map_or_else(String::new, |x| x.to_string_lossy().into_owned());
                let body = match media(&name) {
                    Media::Video => Body::Video(MovieSource::Bytes(Arc::new(bytes.clone()))),
                    Media::Image => Body::Image(vec![frame_from_standard(&bytes, &name)?]),
                    _ => Body::Info(Vec::new()),
                };
                Ok(Content {
                    key: loc.key(),
                    name,
                    bytes: Arc::new(bytes),
                    info: String::new(),
                    notes: Vec::new(),
                    body,
                    edit: None,
                    merged: None,
                    diff: None,
                    inspect: None,
                })
            }
        }
    }
    fn tools(&self, _settings: &EngineSettings) -> Vec<Tool> {
        Vec::new()
    }
    fn rebuild(&self, edit: &Edit, text: &str, _settings: &EngineSettings, task: &Task) -> Result<String> {
        task.check()?;
        let fields: Vec<_> = edit.kind.split('\t').collect();
        let [kind, archive, member] = fields.as_slice() else { bail!("invalid Softpal edit kind") };
        let Some(ext) = kind.strip_prefix("softpal:") else { bail!("invalid Softpal edit kind") };
        let pack = self.pack_by_label(archive)?;
        let &index = pack.names.get(&member.to_ascii_lowercase()).context("member not found")?;
        let source = pack.data.payload(index)?;
        let built = match ext {
            "mix" if member.to_ascii_lowercase().ends_with(".mix") => crate::script::mix_bytes(text, source.len() / 64)?,
            "ani" if member.to_ascii_lowercase().ends_with(".ani") => crate::script::ani_bytes(text, source.len())?,
            "dat" if member.to_ascii_lowercase().ends_with(".dat") => crate::dat::rebuild(member, text, source)?,
            _ => bail!("unsupported Softpal edit type"),
        };
        let work = self.work();
        let out = vnab_core::workplace::ARCHIVE_OUT.under(&work).join(&pack.label);
        let base = if out.exists() { Archive::open(&out)? } else { Archive::open(&pack.path)? };
        let target = base.index_of(member).context("member missing from output PAC")?;
        let result = base.replace_member(target, &built)?;
        drop(base);
        task.check()?;
        vnab_core::fsx::write(&out, &result)?;
        vnab_core::fsx::write(&edit.saved, text.as_bytes())?;
        Ok(trf!("已保存：{}；回封：{}", "saved: {}; repacked: {}", edit.saved.display(), out.display()))
    }
    fn gallery(&self, _settings: &EngineSettings, _task: &Task) -> Result<Option<Arc<dyn vnab_core::engine::Gallery>>> {
        Ok(Some(Arc::new(crate::gallery::SoftpalGallery::build(self))))
    }
    fn analyze(&self) -> Vec<(String, String)> {
        vec![(tr!("封包", "Archives").into(), self.archive_count().to_string()), (tr!("成员", "Members").into(), self.member_count().to_string())]
    }
}

pub fn cli_help() -> String {
    "vnab softpal -g <game-folder> info | list <archive.pac> | extract <archive.pac> <member> <output-file> [--png]".into()
}

pub fn run_cli(args: &[String], task: &Task) -> Result<()> {
    let mut i = 0;
    let mut root = None;
    while i < args.len() {
        if args[i] == "-g" || args[i] == "--game" {
            root = args.get(i + 1).map(PathBuf::from);
            i += 2;
        } else {
            break;
        }
    }
    let root = root.unwrap_or(std::env::current_dir()?);
    let game = SoftpalGame::open_task(&root, task)?;
    match args.get(i).map(String::as_str) {
        Some("info") => {
            println!("{}: {} PAC, {} members", root.display(), game.archive_count(), game.member_count());
            for p in &game.packs {
                println!("{}: {}", p.label, p.data.entries().len());
            }
        }
        Some("list") => {
            let pack = game.pack_by_label(args.get(i + 1).context(cli_help())?)?;
            for e in pack.data.entries() {
                println!("{}\t{}", e.name, e.size);
            }
        }
        Some("extract") => {
            let pack = game.pack_by_label(args.get(i + 1).context(cli_help())?)?;
            let name = args.get(i + 2).context(cli_help())?;
            let out = Path::new(args.get(i + 3).context(cli_help())?);
            let &entry = pack.names.get(&name.to_ascii_lowercase()).context("member not found")?;
            task.check()?;
            if args.get(i + 4).is_some_and(|x| x == "--png") {
                let frame = game.render_member(pack, entry)?;
                let file = std::fs::File::create(out).with_context(|| out.display().to_string())?;
                let mut png = png::Encoder::new(file, frame.width, frame.height);
                png.set_color(png::ColorType::Rgba);
                png.set_depth(png::BitDepth::Eight);
                png.write_header()?.write_image_data(&frame.pixels)?;
            } else {
                std::fs::write(out, pack.data.payload(entry)?).with_context(|| out.display().to_string())?;
            }
            println!("{}", out.display());
        }
        _ => bail!("{}", cli_help()),
    }
    Ok(())
}
