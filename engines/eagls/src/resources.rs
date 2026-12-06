//! 将脚本中的资源名称解析到实际散文件或 PAK 封包成员。
//! 仅记录静态来源，不执行游戏脚本。

use std::collections::{BTreeMap, BTreeSet};

use crate::pak;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Image,
    Audio,
    Script,
    Movie,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Resource {
    pub archive: Option<String>,
    pub member: String,
    pub size: u64,
}

impl Resource {
    pub fn path(&self) -> String {
        match &self.archive {
            Some(archive) => format!("{archive}/{}", self.member),
            None => self.member.clone(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    /// 路径显式指定了某个散文件或封包成员。
    Explicit,
    /// 字面量名称按引擎查找优先级唯一匹配到了资源。
    Static,
    Missing,
    Ambiguous,
    Unavailable,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Resolution {
    pub requested: String,
    pub status: Status,
    /// 最高命中优先级下的候选资源；多于一个则视为歧义。
    pub candidates: Vec<Resource>,
}

impl Resolution {
    pub fn unique(&self) -> Option<&Resource> {
        match self.candidates.as_slice() {
            [resource] => Some(resource),
            _ => None,
        }
    }
}

#[derive(Default)]
pub struct Catalog {
    resources: Vec<Resource>,
    unavailable: Vec<(String, String)>,
    paths: BTreeMap<String, usize>,
    names: BTreeMap<String, Vec<usize>>,
    /// 引擎找散文件的目录（相对游戏目录、小写）：图片、声音、脚本（`EAGLS.INI`，没写时是引擎的默认 `cg` `wave` `script`）。
    pub dirs: [String; 3],
}

impl Catalog {
    pub fn new() -> Self {
        Self { dirs: ["cg".to_owned(), "wave".to_owned(), "script".to_owned()], ..Self::default() }
    }

    pub fn add_unavailable(&mut self, archive: impl Into<String>, error: impl Into<String>) {
        self.unavailable.push((archive.into(), error.into()));
    }

    pub fn unavailable(&self) -> &[(String, String)] {
        &self.unavailable
    }

    /// 封包路径相对于游戏根目录（例如 "CG/CGPACK.idx"），
    /// 关联到浏览位置时应保留该相对路径。
    pub fn add_archive(&mut self, archive: impl Into<String>, entries: &[pak::Entry]) {
        let archive = normalized(&archive.into());
        for entry in entries {
            self.add(Resource { archive: Some(archive.clone()), member: normalized(&entry.name), size: entry.size });
        }
    }

    pub fn add_loose(&mut self, path: impl Into<String>, size: u64) {
        self.add(Resource { archive: None, member: normalized(&path.into()), size });
    }

    fn add(&mut self, resource: Resource) {
        let path = resource.path().to_lowercase();
        if self.paths.contains_key(&path) {
            return;
        }
        let index = self.resources.len();
        self.paths.insert(path, index);
        let name = if resource.archive.is_some() { resource.member.as_str() } else { basename(&resource.member) };
        let names = BTreeSet::from([name.to_lowercase(), stem(name).to_lowercase()]);
        for name in names {
            self.names.entry(name).or_default().push(index);
        }
        self.resources.push(resource);
    }

    pub fn resolve_literal(&self, kind: Kind, name: &str) -> Resolution {
        let requested = name.to_owned();
        let path = normalized(name);
        let explicit: Vec<_> = self
            .paths
            .get(&path.to_lowercase())
            .and_then(|&index| {
                let resource = &self.resources[index];
                (matches_kind(kind, &resource.member) && (resource.archive.is_some() || path.contains('/'))).then_some(resource.clone())
            })
            .into_iter()
            .collect();
        if !explicit.is_empty() {
            return resolved(requested, explicit, Status::Explicit);
        }

        let mut best = None;
        let mut candidates = Vec::new();
        for &index in self.names.get(&path.to_lowercase()).into_iter().flatten() {
            let resource = &self.resources[index];
            let Some(priority) = priority(kind, &path, resource, &self.dirs) else { continue };
            match best {
                Some(old) if priority > old => continue,
                Some(old) if priority == old => {}
                _ => {
                    best = Some(priority);
                    candidates.clear();
                }
            }
            candidates.push(resource.clone());
        }
        let mut result = resolved(requested, candidates, Status::Static);
        if result.status == Status::Missing && !self.unavailable.is_empty() {
            result.status = Status::Unavailable;
        }
        result
    }

    pub(crate) fn to_cache_bytes(&self) -> Vec<u8> {
        let mut out = Vec::new();
        let push_str = |buf: &mut Vec<u8>, s: &str| {
            buf.extend_from_slice(&(s.len() as u64).to_le_bytes());
            buf.extend_from_slice(s.as_bytes());
        };
        for d in &self.dirs {
            push_str(&mut out, d);
        }
        out.extend_from_slice(&(self.unavailable.len() as u64).to_le_bytes());
        for (a, e) in &self.unavailable {
            push_str(&mut out, a);
            push_str(&mut out, e);
        }
        out.extend_from_slice(&(self.resources.len() as u64).to_le_bytes());
        for r in &self.resources {
            match &r.archive {
                Some(a) => {
                    out.push(1);
                    push_str(&mut out, a);
                }
                None => out.push(0),
            }
            push_str(&mut out, &r.member);
            out.extend_from_slice(&r.size.to_le_bytes());
        }
        out
    }

    pub(crate) fn from_cache_bytes(mut raw: &[u8]) -> Option<Self> {
        let take_u8 = |r: &mut &[u8]| -> Option<u8> {
            let (&b, rest) = r.split_first()?;
            *r = rest;
            Some(b)
        };
        let take_u64 = |r: &mut &[u8]| -> Option<u64> {
            let (head, rest) = r.split_first_chunk::<8>()?;
            *r = rest;
            Some(u64::from_le_bytes(*head))
        };
        let take_str = |r: &mut &[u8]| -> Option<String> {
            let n = usize::try_from(take_u64(r)?).ok()?;
            if n > r.len() {
                return None;
            }
            let (head, rest) = r.split_at(n);
            *r = rest;
            std::str::from_utf8(head).ok().map(str::to_owned)
        };
        let dirs = [take_str(&mut raw)?, take_str(&mut raw)?, take_str(&mut raw)?];
        let mut cat = Self::new();
        cat.dirs = dirs;
        let unavail_len = usize::try_from(take_u64(&mut raw)?).ok()?;
        for _ in 0..unavail_len {
            let a = take_str(&mut raw)?;
            let e = take_str(&mut raw)?;
            cat.unavailable.push((a, e));
        }
        let res_len = usize::try_from(take_u64(&mut raw)?).ok()?;
        for _ in 0..res_len {
            let archive = match take_u8(&mut raw)? {
                0 => None,
                1 => Some(take_str(&mut raw)?),
                _ => return None,
            };
            let member = take_str(&mut raw)?;
            let size = take_u64(&mut raw)?;
            cat.add(Resource { archive, member, size });
        }
        raw.is_empty().then_some(cat)
    }
}

fn resolved(requested: String, mut candidates: Vec<Resource>, found: Status) -> Resolution {
    candidates.sort_by_cached_key(|resource| resource.path().to_lowercase());
    candidates.dedup_by(|a, b| a.path().eq_ignore_ascii_case(&b.path()));
    let status = match candidates.len() {
        0 => Status::Missing,
        1 => found,
        _ => Status::Ambiguous,
    };
    Resolution { requested, status, candidates }
}

fn normalized(path: &str) -> String {
    path.replace('\\', "/").trim_start_matches("./").to_owned()
}

fn extension(name: &str) -> &str {
    name.rsplit_once('.').map_or("", |(_, extension)| extension)
}

fn basename(name: &str) -> &str {
    name.rsplit('/').next().unwrap_or(name)
}

fn stem(name: &str) -> &str {
    name.rsplit_once('.').map_or(name, |(stem, _)| stem)
}

/// `Movie/` 目录下常见的 DirectShow 影片扩展名（`script_resources` 与 `resources` 共用）。
pub(crate) const MOVIE_EXTS: &[&str] = &["mpg", "mpeg", "avi", "wmv", "mp4", "mov"];

fn matches_kind(kind: Kind, name: &str) -> bool {
    let ext = extension(name);
    match kind {
        Kind::Image => ["bmp", "gr"].iter().any(|candidate| ext.eq_ignore_ascii_case(candidate)),
        Kind::Audio => ["wav", "ogg"].iter().any(|candidate| ext.eq_ignore_ascii_case(candidate)),
        Kind::Script => ext.eq_ignore_ascii_case("dat"),
        Kind::Movie => MOVIE_EXTS.iter().any(|candidate| ext.eq_ignore_ascii_case(candidate)),
    }
}

/// 按引擎资源查找顺序打分（数值越小越优先）：散文件目录优先于封包，BMP 优先于 GR，WAV 优先于 OGG，影片仅限 `Movie/` 散文件。
fn priority(kind: Kind, requested: &str, resource: &Resource, dirs: &[String; 3]) -> Option<u8> {
    let under = |d: &str| !d.is_empty() && resource.member.to_ascii_lowercase().starts_with(&format!("{d}/"));
    if !matches_kind(kind, &resource.member) {
        return None;
    }
    let member = if resource.archive.is_some() { resource.member.as_str() } else { basename(&resource.member) };
    let request = if requested.contains('/') { requested } else { basename(requested) };
    let matches = if extension(request).is_empty() { stem(member).eq_ignore_ascii_case(request) } else { member.eq_ignore_ascii_case(request) };
    if !matches {
        return None;
    }
    let ext = extension(&resource.member).to_ascii_lowercase();
    let loose = resource.archive.is_none();
    let path = resource.member.to_ascii_lowercase();
    match kind {
        Kind::Image => match (loose, under(&dirs[0]), ext.as_str()) {
            (true, true, "bmp") => Some(0),
            (true, true, "gr") => Some(1),
            (false, _, "bmp") => Some(2),
            (false, _, "gr") => Some(3),
            (true, _, "bmp") if !path.contains('/') => Some(4),
            _ => None,
        },
        Kind::Audio => match (loose, under(&dirs[1]), ext.as_str()) {
            (true, true, "wav") => Some(0),
            (false, _, "wav") => Some(1),
            (true, true, "ogg") => Some(2),
            (false, _, "ogg") => Some(3),
            _ => None,
        },
        Kind::Script => match (loose, under(&dirs[2])) {
            (true, true) => Some(0),
            (false, _) => Some(1),
            _ => None,
        },
        Kind::Movie => (loose && path.starts_with("movie/")).then_some(0),
    }
}

#[cfg(test)]
#[path = "../test/resources.rs"]
mod tests;
