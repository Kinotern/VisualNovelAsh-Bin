//! Cooked Zen package metadata. Package imports and local names have different numbering.
use crate::read::{Reader, bytes, number, u};
use anyhow::{Context, Result, ensure};
use std::collections::HashMap;

pub type Classes = HashMap<usize, String>;
pub fn global(raw: &[u8]) -> Result<Classes> {
    let mut r = Reader(raw);
    let names = r.names()?;
    let n = r.count(500_000)?;
    let mut classes = HashMap::new();
    for row in r.take(n * 32)?.as_chunks::<32>().0 {
        let name = names.get(u(row, 0)? & 0x3fff_ffff).context("script name")?;
        classes.insert(number(row, 8, 8)?, name.clone());
    }
    Ok(classes)
}
#[derive(Debug)]
pub struct Export {
    pub class: String,
    name_id: usize,
    number: usize,
    pub offset: usize,
    pub len: usize,
    pub template: usize,
    pub outer: usize,
    pub public_id: usize,
}
impl Export {
    pub fn data<'a>(&self, x: &'a [u8]) -> Result<&'a [u8]> {
        bytes(x, self.offset, self.len)
    }
}
pub struct Package<'a> {
    pub names: Vec<String>,
    pub imports: Vec<String>,
    pub exports: Vec<Export>,
    map: &'a [u8],
    hashes: &'a [u8],
    bulk: &'a [u8],
}
fn numbered(s: &str, no: usize) -> String {
    if no == 0 { s.to_string() } else { format!("{s}_{}", no - 1) }
}
fn normalize(name: &str) -> Option<String> {
    name.strip_prefix("/Game/").map(|p| format!("{p}.uasset"))
}
impl<'a> Package<'a> {
    pub fn parse(x: &'a [u8], classes: &Classes) -> Result<Self> {
        let header = u(x, 4)?;
        let head = bytes(x, 0, header)?;
        let mut r = Reader(head.get(60..).context("Zen package header")?);
        let names = r.names()?;
        let padding = r.int(8)?;
        r.take(padding)?;
        let len = r.int(8)?;
        let bulk = r.take(len)?;
        let im = u(head, 28)?;
        let ex = u(head, 32)?;
        let end = u(head, 36)?;
        ensure!(im <= ex && ex <= end && end <= header && (end - ex).is_multiple_of(72));
        let mut exports = Vec::new();
        for row in head[ex..end].as_chunks::<72>().0 {
            let class = classes.get(&number(row, 32, 8)?).map_or("?", String::as_str);
            let offset = header.checked_add(number(row, 0, 8)?).context("export offset")?;
            exports.push(Export {
                name_id: u(row, 16)? & 0x3fff_ffff,
                number: u(row, 20)?,
                class: class.to_owned(),
                offset,
                len: number(row, 8, 8)?,
                template: number(row, 48, 8)?,
                outer: number(row, 24, 8)?,
                public_id: number(row, 56, 8)?,
            });
        }
        let mut inp = Reader(head.get(u(head, 48)?..).context("import package names")?);
        let mut imports = inp.names()?;
        for name in &mut imports {
            let full = numbered(name, inp.next()?);
            *name = normalize(&full).unwrap_or(full);
        }
        let hashes = head.get(u(head, 24)?..im).context("import hashes")?;
        Ok(Self { names, imports, exports, hashes, map: &head[im..ex], bulk })
    }
    pub fn export_name(&self, e: &Export) -> String {
        self.names.get(e.name_id).filter(|n| n.len() <= 1024).map_or_else(|| "?".to_owned(), |n| numbered(n, e.number))
    }
    pub fn has(&self, c: &str) -> bool {
        self.exports.iter().any(|e| e.class == c)
    }
    pub fn export(&self, c: &str) -> Result<&Export> {
        self.exports.iter().find(|e| e.class == c).context("missing export")
    }
    pub fn reference(&self, idx: i32) -> Result<&str> {
        ensure!(idx < 0);
        let id = number(self.map, (idx.unsigned_abs() as usize - 1) * 8, 8)?;
        ensure!(id >> 62 == 2);
        Ok(self.imports.get((id >> 32) & 0x3fff_ffff).context("package reference")?)
    }
    pub fn template(&self, e: &Export) -> Option<(&str, usize)> {
        let t = e.template;
        if t >> 62 != 2 {
            return None;
        }
        let key = self.imports.get((t >> 32) & 0x3fff_ffff)?;
        let id = number(self.hashes, (t & 0xffff_ffff) * 8, 8).ok()?;
        Some((key, id))
    }
    pub fn has_bulk(&self) -> bool {
        !self.bulk.is_empty()
    }
    pub fn bulk_count(&self) -> usize {
        self.bulk.len() / 32
    }
    pub fn first_bulk(&self) -> Result<(usize, usize, usize)> {
        self.bulk_entry(0)
    }
    pub fn bulk_entry(&self, index: usize) -> Result<(usize, usize, usize)> {
        let row = bytes(self.bulk, index.checked_mul(32).context("bulk index")?, 32)?;
        Ok((number(row, 0, 8)?, number(row, 16, 8)?, u(row, 24)?))
    }
    pub fn paths(&self) -> impl Iterator<Item = String> + '_ {
        self.names.iter().filter_map(|name| normalize(name))
    }
    // Only known Chobi command layouts; do not mistake the containing name table for calls.
    pub fn command(&self, e: &Export, x: &[u8]) -> Option<String> {
        let d = e.data(x).ok()?;
        let at = match (e.class.as_str(), d.get(..2)?) {
            ("BCS_ChobiCommand_PlaySequence", [0, 3]) => 12,
            ("BCS_ChobiCommand_PlayMovie" | "BCS_ChobiCommand_ChangeComicImage", [0, 3 | 5]) => 12,
            ("BCS_ChobiCommand_PlayFullscreenMovie", [128, 4]) => 15,
            ("BCS_ChobiCommand_PlayFullscreenMovie", [128, 5 | 7 | 9]) => 13,
            _ => return None,
        };
        if d.get(at - 2..at)? != [0, 3] {
            return None;
        }
        normalize(&numbered(self.names.get(u(d, at).ok()?)?, u(d, at + 4).ok()?))
    }
    pub fn movie(&self, x: &[u8]) -> Result<String> {
        let data = self.export("FileMediaSource")?.data(x)?;
        let path = Reader(data.get(2..).context("movie source")?).string()?;
        let path = path.strip_prefix("./").context("not a relative media source")?.replace('\\', "/");
        crate::read::safe(&path)?;
        Ok(path)
    }
}
