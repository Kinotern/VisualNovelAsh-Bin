use crate::archive::{Archive, probe};
use anyhow::{Context, Result, ensure};
use std::{
    collections::BTreeMap,
    io::Read,
    path::{Path, PathBuf},
    sync::Arc,
};
use vnab_core::{Task, browse::MovieSource};

pub enum Source {
    File(PathBuf),
    Member(Arc<Archive>, usize),
}
pub struct Asset {
    pub name: String,
    pub source: Source,
}
pub struct Catalog {
    pub root: PathBuf,
    pub assets: Vec<Asset>,
    pub names: BTreeMap<String, usize>,
    lower_names: BTreeMap<String, usize>,
}
pub fn game_dir(root: &Path) -> PathBuf {
    let root = if root.is_file() { root.parent().unwrap_or(root) } else { root };
    if root.join("game").is_dir() { root.join("game") } else { root.into() }
}
pub fn extension(name: &str) -> String {
    Path::new(name).extension().unwrap_or_default().to_string_lossy().to_ascii_lowercase()
}
pub fn picture(name: &str) -> bool {
    matches!(extension(name).as_str(), "jpg" | "jpeg" | "png" | "webp" | "avif" | "bmp" | "gif")
}
pub fn video(name: &str) -> bool {
    matches!(extension(name).as_str(), "webm" | "mp4" | "ogv" | "mkv" | "avi" | "wmv")
}
pub fn audio(name: &str) -> bool {
    matches!(extension(name).as_str(), "opus" | "ogg" | "mp3" | "wav" | "flac" | "m4a")
}
pub fn image_magic(bytes: &[u8]) -> bool {
    bytes.starts_with(b"\x89PNG\r\n\x1a\n")
        || bytes.starts_with(b"\xff\xd8\xff")
        || bytes.starts_with(b"GIF87a")
        || bytes.starts_with(b"GIF89a")
        || (bytes.len() >= 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP")
        || (bytes.len() >= 2 && bytes[0] == b'B' && bytes[1] == b'M')
}
pub fn audio_magic(bytes: &[u8]) -> bool {
    bytes.starts_with(b"OggS")
        || bytes.starts_with(b"fLaC")
        || bytes.starts_with(b"ID3")
        || (bytes.len() >= 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WAVE")
        || (bytes.len() >= 2 && bytes[0] == 0xff && bytes[1] & 0xe0 == 0xe0)
}
impl Asset {
    pub fn prefix(&self, limit: usize, task: &Task) -> Result<Vec<u8>> {
        task.check()?;
        match &self.source {
            Source::File(p) => {
                let mut b = Vec::new();
                std::fs::File::open(p)?.take(limit as u64).read_to_end(&mut b)?;
                task.check()?;
                Ok(b)
            }
            Source::Member(p, i) => p.read_prefix(*i, limit, task),
        }
    }
    pub fn read(&self, task: &Task) -> Result<Vec<u8>> {
        task.check()?;
        match &self.source {
            Source::File(p) => {
                ensure!(std::fs::metadata(p)?.len() <= 512 << 20, "RenPy file exceeds 512 MiB");
                Ok(std::fs::read(p)?)
            }
            Source::Member(p, i) => p.read(*i, task),
        }
    }
    pub fn movie(&self) -> Result<MovieSource> {
        match &self.source {
            Source::File(p) => Ok(MovieSource::File(p.clone())),
            Source::Member(p, i) => p.video(*i),
        }
    }
    pub fn frame(&self, task: &Task) -> Result<vnab_core::browse::Frame> {
        task.check()?;
        if extension(&self.name) == "avif" {
            let frame = crate::avif::frame(&self.read(task)?)?;
            task.check()?;
            return Ok(frame);
        }
        frame(&self.read(task)?)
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
impl Catalog {
    /// Standard Ren'Py search prefix, without executing config.search_prefixes.
    pub fn resolve(&self, name: &str) -> Option<usize> {
        let name = name.replace('\\', "/");
        let image = format!("images/{name}");
        self.names
            .get(&name)
            .or_else(|| self.names.get(&image))
            .or_else(|| self.lower_names.get(&name.to_lowercase()))
            .or_else(|| self.lower_names.get(&image.to_lowercase()))
            .copied()
    }
    pub fn open(root: &Path, task: &Task) -> Result<Self> {
        let base = if root.is_file() || root.file_name().is_some_and(|s| s == "game") { root.parent().unwrap_or(root) } else { root };
        let root = game_dir(base);
        ensure!(root.is_dir(), "RenPy game directory missing");
        let mut files = Vec::new();
        walk(&root, &mut files, task, 0)?;
        files.sort();
        let mut map = BTreeMap::new();
        // RenPy uses reverse lexical archive order; loose files always win.
        for p in files.iter().filter(|p| extension(&p.to_string_lossy()) == "rpa").rev() {
            task.check()?;
            ensure!(probe(p), "unsupported RPA archive: {}", p.display());
            let pack = Arc::new(Archive::open(p, task)?);
            for (i, e) in pack.entries.iter().enumerate() {
                map.entry(e.name.clone()).or_insert_with(|| Source::Member(pack.clone(), i));
            }
        }
        for p in files {
            if extension(&p.to_string_lossy()) != "rpa" {
                map.insert(p.strip_prefix(&root)?.to_string_lossy().replace('\\', "/"), Source::File(p));
            }
        }
        // DDLC stores character preview files beside `game/`, despite their `.chr` extension.
        let external_characters = base.join("characters");
        if external_characters.is_dir() {
            for ent in std::fs::read_dir(&external_characters)? {
                task.check()?;
                let ent = ent?;
                if ent.file_type()?.is_file() && extension(&ent.file_name().to_string_lossy()) == "chr" {
                    map.entry(format!("characters/{}", ent.file_name().to_string_lossy())).or_insert_with(|| Source::File(ent.path()));
                }
            }
        }
        let assets: Vec<_> = map.into_iter().map(|(name, source)| Asset { name, source }).collect();
        let names = assets.iter().enumerate().map(|(i, a)| (a.name.clone(), i)).collect();
        let mut lower_names = BTreeMap::new();
        for (i, a) in assets.iter().enumerate() {
            lower_names.entry(a.name.to_lowercase()).or_insert(i);
        }
        Ok(Self { root, assets, names, lower_names })
    }
    pub fn script(&self, id: usize, task: &Task) -> Result<String> {
        let a = self.assets.get(id).context("invalid RenPy script")?;
        if extension(&a.name) == "rpyc" {
            let source = a.name.trim_end_matches('c');
            if let Some(&i) = self.names.get(source) {
                return self.script(i, task);
            }
            Ok(crate::script::decompile(&a.read(task)?, task)?.join("\n"))
        } else {
            Ok(String::from_utf8(a.read(task)?)?.trim_start_matches('\u{feff}').into())
        }
    }
}
fn walk(dir: &Path, out: &mut Vec<PathBuf>, task: &Task, depth: usize) -> Result<()> {
    ensure!(depth < 64, "RenPy directory nesting limit");
    for ent in std::fs::read_dir(dir)? {
        task.check()?;
        let ent = ent?;
        let ty = ent.file_type()?;
        if ty.is_symlink() {
            continue;
        }
        if ty.is_dir() {
            if !matches!(ent.file_name().to_str(), Some("saves" | "cache" | ".git" | ".vscode" | "__pycache__")) {
                walk(&ent.path(), out, task, depth + 1)?;
            }
        } else if ty.is_file() {
            out.push(ent.path());
            ensure!(out.len() < 1_000_000, "RenPy file count limit");
        }
    }
    Ok(())
}
