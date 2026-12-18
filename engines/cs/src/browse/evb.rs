//! Independent EVB configuration archives; never treated as KIF or mounted by guess.
use anyhow::{Context, Result, ensure};
use std::{
    collections::BTreeMap,
    io::Read,
    path::{Path, PathBuf},
    sync::Arc,
};
use vnab_core::{
    Task,
    browse::{Body, Content, EngineLoc, Item, ItemKind, Loc, Media, Tag},
};
struct Node {
    path: PathBuf,
    root: PathBuf,
    files: Arc<Vec<vnab_core::unpack::EvbFile>>,
    entry: Option<usize>,
    prefix: String,
}
pub fn probe(path: &Path) -> bool {
    let mut h = [0; 4];
    std::fs::File::open(path).and_then(|mut f| f.read_exact(&mut h)).is_ok() && h == *b"EVB\0"
}
impl EngineLoc for Node {
    fn key(&self) -> String {
        format!("evb:{}:{}", self.path.display(), self.entry.map_or_else(|| self.prefix.clone(), |i| self.files[i].path.clone()))
    }
    fn name(&self) -> String {
        self.key()
    }
    fn file_name(&self) -> String {
        self.entry.map_or_else(
            || self.prefix.trim_end_matches('/').rsplit('/').next().unwrap_or_default().into(),
            |i| self.files[i].path.rsplit('/').next().unwrap_or_default().into(),
        )
    }
    fn game_root(&self) -> Option<PathBuf> {
        Some(self.root.clone())
    }
    fn is_container(&self) -> bool {
        self.entry.is_none()
    }
    fn read(&self) -> Result<Vec<u8>> {
        Ok(self.files[self.entry.context("EVB folder has no bytes")?].data.clone())
    }
    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}
pub fn handles(loc: &Loc) -> bool {
    loc.engine::<Node>().is_some()
}
pub fn children(loc: &Loc, root: &Path, task: &Task) -> Result<Vec<Item>> {
    task.check()?;
    let (path, files, prefix) = if let Some(n) = loc.engine::<Node>() {
        if n.entry.is_some() {
            return Ok(Vec::new());
        }
        (n.path.clone(), n.files.clone(), n.prefix.clone())
    } else if let Loc::Path(p) = loc {
        ensure!(std::fs::metadata(p)?.len() <= 256 << 20, "EVB exceeds preview limit");
        (p.clone(), Arc::new(vnab_core::unpack::read_evb_container(&std::fs::read(p)?)?), String::new())
    } else {
        return Ok(Vec::new());
    };
    let mut dirs = BTreeMap::<String, usize>::new();
    let mut items = Vec::new();
    for (i, f) in files.iter().enumerate() {
        task.check()?;
        let Some(tail) = f.path.strip_prefix(&prefix) else { continue };
        if let Some((d, _)) = tail.split_once('/') {
            *dirs.entry(d.into()).or_default() += 1;
        } else {
            items.push(Item {
                name: tail.into(),
                kind: ItemKind::File,
                size: f.data.len() as u64,
                count: None,
                time: 0,
                tag: Tag::media(Media::Text),
                loc: Loc::Engine(Arc::new(Node { path: path.clone(), root: root.into(), files: files.clone(), entry: Some(i), prefix: String::new() })),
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
            loc: Loc::Engine(Arc::new(Node { path: path.clone(), root: root.into(), files: files.clone(), entry: None, prefix: format!("{prefix}{name}/") })),
        });
    }
    Ok(items)
}
pub fn load(loc: &Loc) -> Result<Content> {
    let bytes = Arc::new(loc.read()?);
    let text = std::str::from_utf8(&bytes).context("EVB member is not UTF-8; use Hex")?;
    Ok(Content {
        key: loc.key(),
        name: loc.file_name(),
        body: Body::text(text.trim_start_matches('\u{feff}').lines().map(str::to_owned).collect(), None),
        bytes,
        info: "EVB · UTF-8".into(),
        notes: Vec::new(),
        edit: None,
        merged: None,
        diff: None,
        inspect: None,
    })
}
