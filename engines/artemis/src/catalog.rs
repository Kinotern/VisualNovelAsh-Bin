//! PFS member catalog with the game's verified numbered-volume replacement order.
use crate::archive::{Archive, probe};
use anyhow::{Context, Result};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::Arc,
};
use vnab_core::Task;

#[derive(Clone)]
pub struct Member {
    pub name: String,
    source: Source,
}
#[derive(Clone)]
enum Source {
    Packed { archive: Arc<Archive>, index: usize },
    Loose { path: PathBuf, fallback: Option<(Arc<Archive>, usize)> },
}
impl Member {
    fn packed(archive: Arc<Archive>, index: usize) -> Self {
        Self { name: archive.entries[index].name.clone(), source: Source::Packed { archive, index } }
    }
    pub fn stream(&self) -> Result<Box<dyn vnab_core::browse::MovieStream>> {
        match &self.source {
            Source::Packed { archive, index } => Ok(Box::new(archive.stream(*index)?)),
            Source::Loose { path, fallback } => match std::fs::File::open(path) {
                Ok(file) => Ok(Box::new(file)),
                Err(error) => match fallback {
                    Some((archive, index)) => Ok(Box::new(archive.stream(*index)?)),
                    None => Err(error).with_context(|| format!("opening loose resource {}", path.display())),
                },
            },
        }
    }
    pub fn read(&self, task: &Task) -> Result<Vec<u8>> {
        use std::io::Read;
        match &self.source {
            Source::Packed { archive, index } => archive.read(*index, task),
            Source::Loose { .. } => {
                let mut stream = self.stream()?;
                let mut out = Vec::new();
                let mut buf = [0; 65536];
                loop {
                    task.check()?;
                    let n = stream.read(&mut buf)?;
                    if n == 0 {
                        break;
                    }
                    anyhow::ensure!(out.len() + n <= 512 << 20, "loose resource exceeds in-memory preview limit");
                    out.extend_from_slice(&buf[..n]);
                }
                Ok(out)
            }
        }
    }
    /// Include physical source metadata so replacements cannot reuse an old PSB package.
    pub fn stamp(&self) -> Result<String> {
        let (path, suffix) = match &self.source {
            Source::Packed { archive, index } => (&archive.path, format!("pack:{index}")),
            Source::Loose { path, fallback } => {
                if std::fs::File::open(path).is_err()
                    && let Some((archive, index)) = fallback
                {
                    return Self::packed(archive.clone(), *index).stamp();
                }
                (path, "loose".to_owned())
            }
        };
        let meta = std::fs::metadata(path)?;
        Ok(format!("artemis:{}:{}:{:?}:{suffix}", path.display(), meta.len(), meta.modified().ok()))
    }
    fn archive(&self) -> Option<&Archive> {
        match &self.source {
            Source::Packed { archive, .. } => Some(archive),
            Source::Loose { .. } => None,
        }
    }
}
#[derive(Clone)]
pub struct Catalog {
    pub root: PathBuf,
    pub packs: Vec<Arc<Archive>>,
    members: HashMap<String, Member>,
}
fn key(s: &str) -> String {
    s.replace('\\', "/").to_lowercase()
}
fn family(path: &Path) -> String {
    let name = path.file_name().unwrap_or_default().to_string_lossy().to_lowercase();
    match name.rsplit_once('.') {
        Some((base, s)) if s.len() == 3 && s.bytes().all(|b| b.is_ascii_digit()) => base.into(),
        _ => name,
    }
}
impl Catalog {
    pub fn with_member(&self, archive: Arc<Archive>, index: usize) -> Self {
        let mut c = self.clone();
        let name = archive.entries[index].name.clone();
        c.members.insert(key(&name), Member::packed(archive, index));
        c
    }
    /// Pin an explicitly selected physical resource, including offline output paths.
    /// Its dependencies continue to use the effective game catalog.
    pub fn with_loose(&self, name: &str, path: PathBuf) -> Self {
        let mut c = self.clone();
        c.members.insert(key(name), Member { name: name.to_owned(), source: Source::Loose { path, fallback: None } });
        c
    }
    pub fn open(root: &Path, task: &Task) -> Result<Self> {
        let mut paths = Vec::new();
        for e in std::fs::read_dir(root).with_context(|| format!("reading {}", root.display()))? {
            let p = e?.path();
            if p.is_file() && probe(&p) {
                paths.push(p);
            }
        }
        paths.sort_by_key(|p| p.file_name().unwrap_or_default().to_string_lossy().to_lowercase());
        // Explicit engine behavior: base archive followed by basename.NNN, each replacing
        // entries from the preceding volume. Keep unrelated archives deterministic.
        let mut numbered = Vec::new();
        let mut ordinary = Vec::new();
        for p in paths {
            let n = p.file_name().unwrap_or_default().to_string_lossy().to_string();
            if let Some((base, suf)) = n.rsplit_once('.')
                && suf.len() == 3
                && suf.bytes().all(|b| b.is_ascii_digit())
            {
                numbered.push((base.to_lowercase(), suf.parse::<u16>().unwrap_or(0), p));
                continue;
            }
            ordinary.push(p);
        }
        numbered.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.cmp(&b.1)));
        ordinary.sort_by_key(|p| p.file_name().unwrap_or_default().to_string_lossy().to_lowercase());
        let mut ordered = Vec::new();
        // Treat each ordinary archive and its numbered siblings as a unit; numbered
        // volumes only follow a base whose filename stem exactly matches.
        for base in ordinary {
            let stem = base.file_name().unwrap_or_default().to_string_lossy().to_lowercase();
            ordered.push(base);
            let mut siblings: Vec<_> = numbered.iter().filter(|x| x.0 == stem).collect();
            siblings.sort_by_key(|x| x.1);
            ordered.extend(siblings.into_iter().map(|x| x.2.clone()));
        }
        // Orphan numbered archives have no established base relationship; retain them last.
        for x in numbered {
            if !ordered.iter().any(|p| p.file_name().unwrap_or_default().to_string_lossy().to_lowercase() == x.0) {
                ordered.push(x.2);
            }
        }
        let mut packs = Vec::new();
        let mut members = HashMap::<String, Member>::new();
        for p in ordered {
            task.check()?;
            let a = Arc::new(Archive::open(&p, task)?);
            for (i, e) in a.entries.iter().enumerate() {
                if let Some(old) = members.get(&key(&e.name)) {
                    anyhow::ensure!(
                        family(&old.archive().context("expected packed member")?.path) == family(&a.path),
                        "ambiguous member across unrelated PFS families: {}",
                        e.name
                    );
                }
                members.insert(key(&e.name), Member::packed(a.clone(), i));
            }
            packs.push(a);
        }
        // Amakano3 0x14019cae0: 0x14019cbed tries physical fopen first;
        // only its failure enters the PFS chain at 0x14019ccb6.
        // "Loose" is a source kind, not an extra directory component.
        let packed_paths: std::collections::HashSet<_> = packs.iter().map(|p| p.path.clone()).collect();
        // Offline inventory policy, not an Artemis engine rule: omit this
        // application's output tree and known host cache/log paths. Do not
        // exclude generic resource directory names such as export/cache/logs.
        let mut tool_outputs = vec![vnab_core::workplace::default_for(root)];
        if let Ok(exe) = std::env::current_exe()
            && let Some(parent) = exe.parent()
        {
            tool_outputs.push(parent.join("cache"));
            tool_outputs.push(parent.join("logs"));
        }
        if let Some(cache) = std::env::var_os("VNAB_CACHE_DIR").filter(|p| !p.is_empty()) {
            tool_outputs.push(PathBuf::from(cache));
        }
        let tool_outputs: Vec<_> = tool_outputs.iter().map(|p| key(&p.to_string_lossy())).collect();
        let mut pending = vec![(root.to_path_buf(), 0usize)];
        let mut loose = HashMap::new();
        while let Some((dir, depth)) = pending.pop() {
            task.check()?;
            anyhow::ensure!(depth <= 64, "loose resource directories exceed 64 levels");
            for entry in std::fs::read_dir(&dir).with_context(|| format!("reading {}", dir.display()))? {
                task.check()?;
                let entry = entry?;
                let kind = entry.file_type()?;
                let path = entry.path();
                // Do not leave the resource root through links/junctions.
                if kind.is_symlink() || is_reparse(&entry.metadata()?) {
                    continue;
                }
                if kind.is_dir() {
                    if tool_outputs.contains(&key(&path.to_string_lossy())) {
                        continue;
                    }
                    pending.push((path, depth + 1));
                } else if kind.is_file() && !packed_paths.contains(&path) {
                    anyhow::ensure!(loose.len() < 1_000_000, "too many loose resource files");
                    let relative = path.strip_prefix(root)?.to_str().context("non-Unicode loose resource path")?.replace('\\', "/");
                    vnab_core::fsx::check_rel_path(&relative)?;
                    let fallback = members.get(&key(&relative)).and_then(|m| match &m.source {
                        Source::Packed { archive, index } => Some((archive.clone(), *index)),
                        Source::Loose { .. } => None,
                    });
                    let old = loose.insert(key(&relative), Member { name: relative, source: Source::Loose { path, fallback } });
                    anyhow::ensure!(old.is_none(), "ambiguous case-insensitive loose resource name");
                }
            }
        }
        members.extend(loose);
        Ok(Self { root: root.into(), packs, members })
    }
    pub fn resolve(&self, name: &str) -> Result<Member> {
        self.members.get(&key(name)).cloned().with_context(|| format!("PFS member not found: {name}"))
    }
    pub fn read(&self, name: &str, task: &Task) -> Result<Vec<u8>> {
        let m = self.resolve(name)?;
        m.read(task)
    }
    /// Render a catalog resource. IPT file fields refer to image payloads first;
    /// the declaration may have exactly the same basename as its PNG patch.
    /// references with an extension are resolved exactly. IPT image references are
    /// relative to the containing IPT and guarded against cycles/deep recursion.
    pub fn render(&self, name: &str, task: &Task) -> Result<Vec<vnab_core::browse::Frame>> {
        self.render_inner(name, task, &mut Vec::new())
    }
    fn render_inner(&self, name: &str, task: &Task, stack: &mut Vec<String>) -> Result<Vec<vnab_core::browse::Frame>> {
        task.check()?;
        anyhow::ensure!(stack.len() < 32, "IPT reference nesting exceeds 32: {name}");
        let parent = stack.last().and_then(|p| p.rsplit_once('/').map(|x| x.0)).unwrap_or("");
        let member = self.image_member(name, parent)?;
        let id = key(&member.name);
        anyhow::ensure!(!stack.contains(&id), "cyclic IPT reference: {} -> {}", stack.join(" -> "), member.name);
        let ext = Path::new(&member.name).extension().unwrap_or_default().to_string_lossy().to_ascii_lowercase();
        if matches!(ext.as_str(), "png" | "jpg" | "jpeg" | "bmp" | "webp") {
            return Ok(vec![crate::game::frame(&self.read(&member.name, task)?)?]);
        }
        anyhow::ensure!(ext == "ipt", "unsupported render resource: {}", member.name);
        stack.push(id);
        let bytes = self.read(&member.name, task)?;
        let mut resolver = |relative: &str| -> Result<vnab_core::browse::Frame> {
            self.render_inner(relative, task, stack)?.into_iter().next().context("referenced resource rendered no frames")
        };
        let result = crate::ipt::render(&member.name, &bytes, &mut resolver, task);
        stack.pop();
        result
    }
    pub(crate) fn image_member(&self, name: &str, parent: &str) -> Result<Member> {
        let relative = name.replace('\\', "/");
        let candidate = if parent.is_empty() || relative.starts_with("image/") { relative } else { format!("{parent}/{relative}") };
        let member = if Path::new(&candidate).extension().is_some() {
            self.resolve(&candidate)?
        } else {
            let mut found = None;
            for ext in ["png", "jpg", "ipt"] {
                if let Ok(m) = self.resolve(&format!("{candidate}.{ext}")) {
                    found = Some(m);
                    break;
                }
            }
            found.with_context(|| format!("resource not found (tried .png/.jpg/.ipt): {candidate}"))?
        };
        Ok(member)
    }
    /// Validate dependency paths without loading or composing image buffers.
    pub fn check_image_sources(&self, name: &str, task: &Task) -> Result<()> {
        self.check_sources_inner(name, task, &mut Vec::new())
    }
    fn check_sources_inner(&self, name: &str, task: &Task, stack: &mut Vec<String>) -> Result<()> {
        task.check()?;
        anyhow::ensure!(stack.len() < 32, "IPT references too deep");
        let parent = stack.last().and_then(|p| p.rsplit_once('/').map(|x| x.0)).unwrap_or("");
        let member = self.image_member(name, parent)?;
        let id = key(&member.name);
        anyhow::ensure!(!stack.contains(&id), "cyclic IPT reference: {}", member.name);
        if crate::game::extension(&member.name) != "ipt" {
            return Ok(());
        }
        let sources = crate::ipt::sources(&self.read(&member.name, task)?)?;
        stack.push(id);
        for source in sources {
            self.check_sources_inner(&source, task, stack)?;
        }
        stack.pop();
        Ok(())
    }
    pub fn stamp(&self) -> Option<String> {
        use vnab_core::cache::{Scope, Stamp, kind};
        let mut stamp = Stamp::for_scope(Scope::engine("artemis", kind::GALLERY), 7);
        stamp.path(&self.root);
        stamp.module();
        for pack in &self.packs {
            if !stamp.file(&pack.path) {
                return None;
            }
        }
        let mut loose: Vec<_> = self.members.values().filter(|m| matches!(m.source, Source::Loose { .. })).collect();
        loose.sort_by(|a, b| a.name.cmp(&b.name));
        for member in loose {
            stamp.str(&member.name);
            if let Source::Loose { path, .. } = &member.source
                && !stamp.file(path)
            {
                return None;
            }
        }
        Some(stamp.finish_hex())
    }
    pub fn names(&self) -> impl Iterator<Item = &str> {
        self.members.values().map(|m| m.name.as_str())
    }
}

#[cfg(windows)]
fn is_reparse(meta: &std::fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    meta.file_attributes() & 0x400 != 0
}
#[cfg(not(windows))]
fn is_reparse(_: &std::fs::Metadata) -> bool {
    false
}
